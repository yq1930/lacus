# lacus-repeat

Repeat is the `/loop` plugin: a rutis plugin installed by the `lacus` product
profile through `install(&mut AgentBuilder)`. The App Server production library
does not depend on or install this crate; an embedding host chooses it
explicitly.

The process row registers two parts. The Session part registers
`session.repeat.set` and `session.repeat.clear`, contributes the
`schedule_wakeup` tool, and adds the `<lacus-repeat>` guide entry; a member
Session gets none of them. The branch part folds the branch's facts into the
loop in force, writes each run once it is due and the branch is idle, writes
the loop's end, holds the Session while a loop runs, and provides
`RepeatLoop` for the Session part.

Inputs, texts, the fold and the decisions are defined in the
[Repeat design](../../docs/design/plugins/Repeat.md). Every model-facing text
lives in `src/text.rs`.
