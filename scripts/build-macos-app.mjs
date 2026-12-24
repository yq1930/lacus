import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import path from 'node:path';

const args = process.argv.slice(2);
const allowedFlags = new Set(['--debug', '--fast', '--no-remote', '--no-cache']);
assert(args.every((arg) => allowedFlags.has(arg)),
  'Usage: node scripts/build-macos-app.mjs [--debug] [--fast] [--no-remote] [--no-cache]');
assert(process.platform === 'darwin' && process.arch === 'arm64',
  'Build Lacus.app on an Apple Silicon Mac.');
assert(['http:', 'https:'].includes(URL.parse(process.env.LACUS_ACCOUNT_URL ?? '')?.protocol),
  'Set LACUS_ACCOUNT_URL to the http(s) URL of the Lacus account service; Lacus.app cannot sign in without it.');

const buildStartedAt = Date.now();
const repo = path.resolve(import.meta.dirname, '..');
const desktop = path.join(repo, 'desktop');
const web = path.join(repo, 'web');
const stage = path.join(repo, 'staging/macos-app');
const profile = args.includes('--debug') ? 'debug' : 'release';
const fast = args.includes('--fast');
const useCache = fast && !args.includes('--no-cache');
const includeRemote = !args.includes('--no-remote');
const target = 'aarch64-apple-darwin';
/** Persistent release-only build cache outside the repository (~/Library/Caches/lacus-build). */
const cacheRoot = process.env.LACUS_BUILD_CACHE_DIR || path.join(homedir(), 'Library/Caches/lacus-build');
const backendTargetDir = useCache ? path.join(cacheRoot, 'cargo-backend') : path.join(repo, 'target');
const desktopTargetDir = useCache ? path.join(cacheRoot, 'cargo-desktop') : path.join(desktop, 'src-tauri/target');
/** The backends an SSH host running Linux gets, as `remote/<name>.tar.gz`; glibc 2.28 or newer. */
const linuxTargets = [['linux-x64', 'x86_64-unknown-linux-gnu', 'x86-64'], ['linux-arm64', 'aarch64-unknown-linux-gnu', 'ARM aarch64']];
/** cargo-zigbuild and Zig, pinned to these wheels, in a venv kept across builds. */
const zigbuild = useCache ? path.join(cacheRoot, 'zigbuild') : path.join(repo, 'staging/zigbuild');
const zigbuildWheels = [
  'cargo-zigbuild==0.24.1 --hash=sha256:7b832d824bbf852b9a99b02a0dfa2166a00462fc237c2387d15a67c385755795',
  'ziglang==0.14.1 --hash=sha256:eae7d46746b8e80a4d1a8369b09f7a6aace973ee39207b1b63cfb6bb086e84dc',
];
const env = { ...process.env, CARGO_INCREMENTAL: fast ? '1' : '0' };
delete env.RUSTC_WRAPPER;
if (fast && profile === 'release') {
  env.CARGO_PROFILE_RELEASE_OPT_LEVEL = '1';
  env.CARGO_PROFILE_RELEASE_LTO = 'false';
  env.CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '32';
}
const backendEnv = { ...env, CARGO_TARGET_DIR: backendTargetDir };
const desktopEnv = { ...env, CARGO_TARGET_DIR: desktopTargetDir };

function formatDuration(ms) {
  const seconds = Math.round(ms / 1000);
  const mins = Math.floor(seconds / 60);
  const rem = seconds % 60;
  return mins > 0 ? `${mins}m ${rem}s` : `${rem}s`;
}

function run(command, parameters, cwd = repo, environment = env) {
  const result = spawnSync(command, parameters, { cwd, env: environment, stdio: 'inherit' });
  assert.ifError(result.error);
  assert.equal(result.status, 0, `${command} ${parameters.join(' ')} failed`);
}

function runAsync(command, parameters, cwd = repo, environment = env) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, parameters, { cwd, env: environment, stdio: 'inherit' });
    child.on('error', reject);
    child.on('exit', (code, signal) => {
      if (code === 0) resolve();
      else reject(new Error(`${command} ${parameters.join(' ')} failed (code=${code ?? 'null'}, signal=${signal ?? 'none'})`));
    });
  });
}

function read(command, parameters, cwd = repo) {
  return execFileSync(command, parameters, { cwd, env, encoding: 'utf8' }).trim();
}

async function ensureNpmDeps(dir) {
  const lock = path.join(dir, 'package-lock.json');
  const installedLock = path.join(dir, 'node_modules/.package-lock.json');
  if (fast && existsSync(installedLock) && existsSync(lock) && statSync(installedLock).mtimeMs >= statSync(lock).mtimeMs) {
    return;
  }
  await runAsync('npm', ['ci', '--prefix', dir, '--ignore-scripts', '--no-audit', '--no-fund', '--registry=https://registry.npmjs.org']);
}

async function prepareIcons(outputDir) {
  const iconFile = path.join(desktop, 'icon.png');
  if (!useCache) {
    await runAsync('npm', ['exec', '--', 'tauri', 'icon', iconFile, '--output', outputDir], desktop);
    return;
  }
  const hash = createHash('sha256').update(readFileSync(iconFile)).digest('hex').slice(0, 16);
  const cachedDir = path.join(cacheRoot, 'icons', hash);
  if (!existsSync(path.join(cachedDir, 'icon.icns')) || !existsSync(path.join(cachedDir, 'icon.png'))) {
    rmSync(cachedDir, { recursive: true, force: true });
    mkdirSync(cachedDir, { recursive: true });
    await runAsync('npm', ['exec', '--', 'tauri', 'icon', iconFile, '--output', cachedDir], desktop);
  }
  cpSync(cachedDir, outputDir, { recursive: true });
}

const sourceBranch = 'master';
const checkoutBranch = read('git', ['branch', '--show-current']);
assert(!checkoutBranch || checkoutBranch === sourceBranch, 'Build Lacus.app from master or a detached checkout of origin/master.');
assert.equal(read('git', ['status', '--porcelain']), '', 'Build Lacus.app from a clean worktree.');
run('git', ['fetch', '--no-tags', 'origin', 'refs/heads/master:refs/remotes/origin/master']);
const sourceCommit = read('git', ['rev-parse', 'origin/master']);

function verifySource() {
  assert.equal(read('git', ['branch', '--show-current']), checkoutBranch,
    'The build branch changed; build again from master.');
  assert.equal(read('git', ['rev-parse', 'HEAD']), sourceCommit,
    'HEAD must match origin/master. Update the build checkout before packaging.');
  assert.equal(read('git', ['status', '--porcelain']), '', 'The build worktree must remain clean.');
}

verifySource();
const version = JSON.parse(readFileSync(path.join(repo, 'npm/package.json'), 'utf8')).version;
assert.equal(JSON.parse(readFileSync(path.join(desktop, 'package.json'), 'utf8')).version, version,
  'Keep desktop/package.json and npm/package.json at the same product version.');

const binary = path.join(backendTargetDir, profile, 'lacus');
if (useCache) {
  mkdirSync(backendTargetDir, { recursive: true });
  mkdirSync(desktopTargetDir, { recursive: true });
}

rmSync(stage, { recursive: true, force: true });
mkdirSync(stage, { recursive: true });

const protocolVersion = Number(readFileSync(path.join(repo, 'crates/lacus-app-server/src/protocol.rs'), 'utf8')
  .match(/pub const PROTOCOL_VERSION: u32 = (\d+);/)[1]);

const parallelStartedAt = Date.now();
const frontendStage = (async () => {
  await Promise.all([ensureNpmDeps(desktop), ensureNpmDeps(web)]);
  await runAsync('npm', ['run', 'build', '--prefix', web, '--', '--outDir', path.join(stage, 'web')]);
  assert(existsSync(path.join(stage, 'web/THIRD-PARTY-NOTICES.txt')), 'The frontend must carry its license notices.');
  writeFileSync(path.join(stage, 'web/lacus-web.json'), `${JSON.stringify({ version, protocolVersion, sourceCommit }, null, 2)}\n`);

  mkdirSync(path.join(stage, 'boot'), { recursive: true });
  writeFileSync(path.join(stage, 'boot/index.html'), readFileSync(path.join(web, 'index.html'), 'utf8')
    .replace(/\s*<script type="module" src="\/src\/main\.ts"><\/script>/, '')
    .replace('aria-label="Loading"', 'aria-label="正在启动 Lacus"'));

  mkdirSync(path.join(stage, 'licenses'), { recursive: true });
  for (const file of ['LICENSE', 'NOTICE']) copyFileSync(path.join(repo, file), path.join(stage, 'licenses', file));
  copyFileSync(path.join(repo, 'vendor/aimux/LICENSE'), path.join(stage, 'licenses/aimux-LICENSE'));
  for (const file of ['LICENSE', 'NOTICE']) {
    copyFileSync(path.join(repo, 'vendor/grok-build', file), path.join(stage, 'licenses', `grok-build-${file}`));
  }

  await Promise.all([
    runAsync('node', ['scripts/stage-plugins.mjs', path.join(stage, 'plugins-payload'), '--with', 'workflow']),
    prepareIcons(path.join(stage, 'icons')),
  ]);
})();

const backendStage = runAsync('cargo', ['build', '--locked', '-p', 'lacus', ...(profile === 'release' ? ['--release'] : [])], repo, backendEnv);

await Promise.all([frontendStage, backendStage]);
console.log(`Frontend + macOS backend built in ${formatDuration(Date.now() - parallelStartedAt)}`);

assert.equal(read('lipo', ['-archs', binary]), 'arm64', 'The backend must be Apple Silicon native.');
// The bundled backend is named lacus-cli; its daemon then shows as lacus-server.
copyFileSync(binary, path.join(stage, `lacus-cli-${target}`));
chmodSync(path.join(stage, `lacus-cli-${target}`), 0o755);

mkdirSync(path.join(stage, 'remote'), { recursive: true });
if (includeRemote) {
  if (!existsSync(path.join(zigbuild, 'bin/cargo-zigbuild'))) {
    run('python3', ['-m', 'venv', zigbuild]);
    writeFileSync(path.join(zigbuild, 'requirements.txt'), `${zigbuildWheels.join('\n')}\n`);
    run(path.join(zigbuild, 'bin/pip'), ['install', '--disable-pip-version-check', '--only-binary', ':all:',
      '--require-hashes', '-r', path.join(zigbuild, 'requirements.txt')]);
  }
  run('rustup', ['target', 'add', ...linuxTargets.map(([, triple]) => triple)]);
  const crossEnv = { ...backendEnv, PATH: `${path.join(zigbuild, 'bin')}${path.delimiter}${backendEnv.PATH}` };
  const tarEnv = { ...env, COPYFILE_DISABLE: '1' };
  for (const [name, triple, machine] of linuxTargets) {
    run('cargo', ['zigbuild', '--locked', '-p', 'lacus', '--target', `${triple}.2.28`,
      ...(profile === 'release' ? ['--release'] : [])], repo, crossEnv);
    const linuxBinary = path.join(backendTargetDir, triple, profile, 'lacus');
    assert.match(read('file', ['-b', linuxBinary]), new RegExp(`^ELF 64-bit LSB .*, ${machine},`), `${name} backend`);
    run('tar', ['--no-mac-metadata', '--no-xattrs', '--no-acls', '--no-fflags', '-s', '/^lacus$/lacus-cli/', '-czf',
      path.join(stage, 'remote', `${name}.tar.gz`), '-C', path.dirname(linuxBinary), 'lacus',
      '-C', stage, 'web', 'plugins-payload'], repo, tarEnv);
  }
} else {
  writeFileSync(path.join(stage, 'remote/README.txt'), 'Built with --no-remote; Linux SSH remote backends omitted.\n');
}
verifySource();
writeFileSync(path.join(stage, 'build-info.json'), `${JSON.stringify({
  version, sourceCommit, sourceBranch, sourceRemote: 'origin', sourceRef: 'refs/heads/master', sourceDirty: false,
  target, profile, fastRelease: fast && profile === 'release', remoteIncluded: includeRemote,
  backendVersion: read(binary, ['--version']), builtAt: new Date().toISOString(),
}, null, 2)}\n`);

const tauriStartedAt = Date.now();
run('npm', ['exec', '--', 'tauri', 'build', '--bundles', 'app', '--target', target,
  ...(profile === 'debug' ? ['--debug'] : []), '--', '--locked'], desktop, desktopEnv);
console.log(`Tauri bundle built in ${formatDuration(Date.now() - tauriStartedAt)}`);

const bundle = path.join(desktopTargetDir, target, profile, 'bundle/macos/Lacus.app');
assert(existsSync(bundle), 'Tauri did not produce Lacus.app.');
for (const name of ['Lacus', 'lacus-cli']) {
  assert.equal(read('lipo', ['-archs', path.join(bundle, 'Contents/MacOS', name)]), 'arm64', name);
}
run('codesign', ['--verify', '--deep', '--strict', bundle]);

verifySource();
assert.equal(read('git', ['ls-remote', '--exit-code', '--heads', 'origin', 'refs/heads/master']),
  `${sourceCommit}\trefs/heads/master`, 'Remote master changed during the build; update master and build again.');
const output = path.join(repo, 'dist/macos/Lacus.app');
mkdirSync(path.dirname(output), { recursive: true });
rmSync(output, { recursive: true, force: true });
cpSync(bundle, output, { recursive: true, preserveTimestamps: true });
run('codesign', ['--verify', '--deep', '--strict', output]);
console.log(`Built ${output} in ${formatDuration(Date.now() - buildStartedAt)}`);
