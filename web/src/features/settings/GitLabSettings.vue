<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { readGitLabSettings, type GitLabSettings } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

const s = useSettingsText()
const connection = useConnectionStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const snapshot = ref<GitLabSettings>()
const url = ref("")
const token = ref("")
const busy = ref(false)
const error = ref("")
const saved = ref(false)
let mounted = true

function origin(address: string): string | undefined {
  return URL.canParse(address) ? new URL(address).origin : undefined
}

const address = computed(() => url.value.trim())
/** The saved token goes only to the address it was saved for. */
const keepsToken = computed(() => snapshot.value?.tokenSet === true && address.value !== "" && origin(address.value) === origin(snapshot.value.url))
const dirty = computed(() => snapshot.value !== undefined && (address.value !== snapshot.value.url || token.value !== ""))
const problem = computed(() => {
  if (address.value === "") return token.value === "" ? "" : s("Enter the GitLab address.", "请填写 GitLab 地址。")
  return /^https?:\/\/[^/]/i.test(address.value) && URL.canParse(address.value) ? "" : s("Enter a complete URL, including http:// or https://.", "请填写完整的网址，包含 http:// 或 https://。")
})
bindSettingsDirty(dirty)

function apply(next: GitLabSettings): void {
  snapshot.value = next
  url.value = next.url
  token.value = ""
}
async function load(): Promise<void> {
  if (busy.value) return
  if (dirty.value && !await confirm.value?.open(s("Discard unsaved GitLab settings?", "放弃未保存的 GitLab 设置？"), { confirmLabel: s("Discard", "放弃") })) return
  if (!mounted || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    if (!connection.supports("settings.view")) throw new Error(s("This server cannot change GitLab settings.", "此服务器不支持修改 GitLab 设置。"))
    apply(await connection.client.call("settings.view", { source: "gitlab", scope: "user" }, readGitLabSettings))
  } catch (cause) { error.value = messageFrom(cause) }
  finally { busy.value = false }
}
async function save(): Promise<void> {
  const current = snapshot.value
  if (!current || !dirty.value || problem.value !== "" || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    const document = address.value === "" ? {} : { url: address.value, ...(token.value === "" ? {} : { token: token.value }) }
    const clear = current.tokenSet && token.value === "" && !keepsToken.value ? ["/token"] : []
    apply(await connection.client.call("settings.edit", { source: "gitlab", scope: "user", expectedRevision: current.revision, document, clear }, readGitLabSettings))
    saved.value = true
  } catch (cause) { error.value = messageFrom(cause) }
  finally { busy.value = false }
}
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(load)
onBeforeUnmount(() => {
  mounted = false
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">GitLab</h2>
      <p>{{ s('The Git tab shows the merge request and pipeline of a repository whose origin is on this instance. The token needs the read_api scope and stays on this computer.', '仓库的 origin 在这个实例上时，Git 标签页显示它的合并请求和流水线。令牌需要 read_api 权限，只保存在本机。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" :saved="saved && !dirty" @reload="load" />
    <form v-if="snapshot" class="settings-form" @submit.prevent="save">
      <fieldset class="settings-fieldset" :disabled="busy || !connection.supports('settings.edit')">
        <div class="settings-panel">
          <section class="settings-control-line" aria-labelledby="gitlab-url">
            <div class="settings-control-label"><h3 id="gitlab-url">{{ s('Address', '地址') }}</h3></div>
            <input v-model="url" class="ui-field" data-size="md" type="url" spellcheck="false" autocomplete="off" aria-labelledby="gitlab-url" placeholder="https://gitlab.example.com">
          </section>
          <section class="settings-control-line" aria-labelledby="gitlab-token">
            <div class="settings-control-label">
              <h3 id="gitlab-token">{{ s('Personal access token', '个人访问令牌') }}</h3>
              <p v-if="keepsToken" id="gitlab-token-note">{{ s('Saved. Leave empty to keep it.', '已保存，留空则保持不变。') }}</p>
            </div>
            <input v-model="token" class="ui-field" data-size="md" type="password" autocomplete="new-password" spellcheck="false" aria-labelledby="gitlab-token" :aria-describedby="keepsToken ? 'gitlab-token-note' : undefined" :placeholder="keepsToken ? '••••••••' : ''">
          </section>
        </div>
      </fieldset>
      <p v-if="dirty && problem" class="ui-banner" data-tone="warning" role="alert">{{ problem }}</p>
      <footer class="settings-actions settings-savebar">
        <button class="ui-button" type="submit" data-size="md" data-variant="primary" :disabled="busy || !dirty || problem !== '' || !connection.supports('settings.edit') || connection.phase !== 'connected'">{{ s('Save', '保存') }}</button>
      </footer>
    </form>
  </article>
</template>
