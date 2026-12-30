//! Commits a streaming answer one Markdown block at a time (port of the
//! `createStreamingCommitPlanner` contract).
//!
//! The planner remembers, per stream, how much of the text already went into
//! scrollback (`committed_len`). Each frame it reports the newly closed
//! batches of live streams, and for streams that finished (their settled twin
//! arrived) only the remainder — never the part already written.

/// Lays out one batch of Markdown source at a width.
pub type RenderFn<'a> = dyn Fn(&str, usize) -> Vec<String> + 'a;
use super::split::split_streaming_markdown;
use std::collections::HashMap;

/// An assistant text block as the projection sees it.
#[derive(Debug, Clone)]
pub struct TextBlock<'a> {
    pub id: &'a str,
    pub text: &'a str,
}

/// What a committed batch was rendered from, kept so it can be laid out again
/// at another width (resize, 2.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchSource {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Batch {
    pub lines: Vec<String>,
    pub source: Option<BatchSource>,
    /// The rows extend the block the previous batch began (an open code
    /// fence commits line by line): no blank row before them, and `source`
    /// is the whole block so far, replacing the earlier one.
    pub continues: bool,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Settled block id -> the remainder to write for it.
    pub finalized: HashMap<String, Batch>,
    /// Batches of live streams that closed this frame, in stream order.
    pub active: Vec<Batch>,
}

#[derive(Debug, Clone)]
struct ActiveStream {
    id: String,
    text: String,
    committed_len: usize,
    committed_rows: usize,
    /// Rows of the block at `committed_len` already written (an open fence's
    /// finished lines).
    open_rows: usize,
    /// Byte watermark of `text` covered by `open_rows` while an open fence is
    /// streaming, so prefix matching never collapses to `""` when `committed_len == 0`.
    open_written_len: usize,
    /// The marker run of the fence open at the end of the text.
    open_fence: Option<String>,
    /// The fence open at the end of the text is a diagram (mermaid).
    open_diagram: bool,
}

impl ActiveStream {
    /// Some of the stream is in scrollback: whole blocks, or the finished
    /// lines of an open fence.
    fn wrote(&self) -> bool {
        self.committed_len > 0 || self.open_rows > 0
    }

    fn written_len(&self) -> usize {
        self.committed_len.max(self.open_written_len)
    }

    fn written_prefix(&self) -> &str {
        &self.text[..self.written_len().min(self.text.len())]
    }
}

/// The live part of a stream (see [`StreamPlanner::pending`]).
pub struct Pending<'a> {
    pub text: &'a str,
    /// Rendered rows of `text` already committed: the live region skips them.
    pub written: usize,
    /// The marker run of a fence still open at the end of `text`.
    pub open_fence: Option<&'a str>,
    /// `text` is an open diagram fence: it is drawn only once it closes.
    pub diagram: bool,
}

/// Lays out `text` whose last fence is still open as the code block it will
/// be: the fence is closed for the renderer (an unclosed fence would read as
/// plain text) and the closing row dropped again.
pub fn render_open(
    text: &str,
    open_fence: Option<&str>,
    render: &dyn Fn(&str) -> Vec<String>,
) -> Vec<String> {
    let Some(run) = open_fence else {
        return render(text);
    };
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    let mut rows = render(&format!("{text}{newline}{run}"));
    rows.pop();
    rows
}

#[derive(Default)]
pub struct StreamPlanner {
    active: Vec<ActiveStream>,
    /// Streams whose live row is gone but whose settled twin has not arrived:
    /// forgetting them would commit the settled block whole on top of the rows
    /// already streamed.
    parked: Vec<ActiveStream>,
    revision: Option<u64>,
}

impl StreamPlanner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.active.clear();
        self.parked.clear();
    }

    /// `settled` holds the settled assistant blocks that have not been
    /// written to scrollback yet; a parked stream pairs only with one of them.
    pub fn plan(
        &mut self,
        revision: u64,
        live: &[TextBlock],
        settled: &[TextBlock],
        width: usize,
        render: &RenderFn<'_>,
    ) -> Plan {
        if self.revision != Some(revision) {
            self.revision = Some(revision);
            self.reset();
        }
        self.transfer_reidentified(live);

        let live_ids: Vec<&str> = live.iter().map(|b| b.id).collect();
        let (still, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.active)
            .into_iter()
            .partition(|s| live_ids.contains(&s.id.as_str()));
        self.active = still;
        for stream in gone {
            if stream.wrote() {
                self.parked.push(stream);
            }
        }

        let mut plan = Plan::default();
        let mut used_settled: Vec<&str> = Vec::new();
        for mut stream in std::mem::take(&mut self.parked) {
            let prefix = stream.written_prefix();
            // The row keeps its id when it settles; a prefix match is only for
            // a stream that was re-identified, and an earlier answer with the
            // same text must never be taken for the twin.
            let unused = |b: &&TextBlock| !used_settled.contains(&b.id);
            let twin = settled
                .iter()
                .filter(unused)
                .find(|b| b.id == stream.id && b.text.starts_with(prefix))
                .or_else(|| {
                    (!prefix.is_empty()).then(|| {
                        settled
                            .iter()
                            .filter(unused)
                            .find(|b| b.text.starts_with(prefix))
                    })?
                });
            match twin {
                None => self.parked.push(stream),
                Some(block) => {
                    used_settled.push(block.id);
                    stream.text = block.text.to_owned();
                    let batch = plan_blocks(&mut stream, width, true, render);
                    plan.finalized.insert(block.id.to_owned(), batch);
                }
            }
        }

        for block in live {
            let existing = self.take_active(block.id).or_else(|| self.unpark(block));
            let mut stream = match existing {
                Some(mut stream) if block.text.starts_with(&stream.text) => {
                    if block.text.len() != stream.text.len() {
                        stream.text = block.text.to_owned();
                    }
                    stream
                }
                other => {
                    drop(other);
                    self.parked.clear();
                    ActiveStream {
                        id: block.id.to_owned(),
                        text: block.text.to_owned(),
                        committed_len: 0,
                        committed_rows: 0,
                        open_rows: 0,
                        open_written_len: 0,
                        open_fence: None,
                        open_diagram: false,
                    }
                }
            };
            let batch = plan_blocks(&mut stream, width, false, render);
            if !batch.lines.is_empty() {
                plan.active.push(batch);
            }
            self.active.push(stream);
        }
        plan
    }

    /// The part of a live stream's text whose block is not committed yet,
    /// whether it opens the message, and how many of its rendered rows are
    /// already written (they are skipped). The live region renders this
    /// through the same renderer the commit uses, so a row never changes
    /// shape when it moves from the live region into scrollback.
    pub fn pending(&self, id: &str) -> Option<Pending<'_>> {
        let stream = self.active.iter().find(|s| s.id == id)?;
        Some(Pending {
            text: &stream.text[stream.committed_len..],
            written: stream.open_rows,
            open_fence: stream.open_fence.as_deref(),
            diagram: stream.open_diagram,
        })
    }

    fn take_active(&mut self, id: &str) -> Option<ActiveStream> {
        let index = self.active.iter().position(|s| s.id == id)?;
        Some(self.active.remove(index))
    }

    fn unpark(&mut self, block: &TextBlock) -> Option<ActiveStream> {
        let index = self.parked.iter().position(|s| s.id == block.id)?;
        let prefix = self.parked[index].written_prefix();
        if !block.text.starts_with(prefix) {
            return None;
        }
        Some(self.parked.remove(index))
    }

    /// A live block under a new id continues the stream that already wrote
    /// part of the same text: take over its watermark.
    fn transfer_reidentified(&mut self, live: &[TextBlock]) {
        let live_ids: Vec<&str> = live.iter().map(|b| b.id).collect();
        for block in live {
            if self.active.iter().any(|s| s.id == block.id) {
                continue;
            }
            let candidate = self
                .active
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    let prefix = s.written_prefix();
                    !live_ids.contains(&s.id.as_str())
                        && s.wrote()
                        && !prefix.is_empty()
                        && block.text.starts_with(prefix)
                })
                .max_by_key(|(_, s)| s.written_len())
                .map(|(i, _)| i);
            if let Some(index) = candidate {
                let stream = &mut self.active[index];
                stream.id = block.id.to_owned();
                stream.text = block.text.to_owned();
            }
        }
    }
}

/// A fence the renderer draws from its whole source (a mermaid diagram)
/// rather than line by line.
fn is_diagram(info: Option<&str>) -> bool {
    info.and_then(|info| info.split_whitespace().next())
        .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
}

fn plan_blocks(
    stream: &mut ActiveStream,
    width: usize,
    finalize: bool,
    render: &RenderFn<'_>,
) -> Batch {
    let split = (!finalize).then(|| split_streaming_markdown(&stream.text));
    stream.open_diagram = split
        .as_ref()
        .is_some_and(|s| is_diagram(s.open_fence_info.as_deref()));
    stream.open_fence = split
        .as_ref()
        .and_then(|s| s.open_fence.clone())
        .filter(|_| !stream.open_diagram);
    let end = split.as_ref().map_or(stream.text.len(), |s| s.settled_len);
    let batch = |stream: &ActiveStream, source: &str, lines: Vec<String>| Batch {
        lines: lines[stream.open_rows.min(lines.len())..].to_vec(),
        source: Some(BatchSource {
            text: source.to_owned(),
        }),
        continues: stream.open_rows > 0,
    };
    if end > stream.committed_len {
        let closed;
        let mut source = &stream.text[stream.committed_len..end];
        let cut = finalize.then(|| split_streaming_markdown(&stream.text));
        if let Some(cut) = cut
            && !is_diagram(cut.open_fence_info.as_deref())
            && let Some(run) = cut.open_fence
        {
            let newline = if source.ends_with('\n') { "" } else { "\n" };
            closed = format!("{source}{newline}{run}");
            source = &closed;
        }
        let lines = render(source, width);
        let out = batch(stream, source, lines.clone());
        stream.committed_len = end;
        stream.committed_rows += lines.len();
        stream.open_rows = 0;
        stream.open_written_len = 0;
        return out;
    }
    if let Some(run) = stream.open_fence.clone() {
        let stable = stream.text.rfind('\n').map_or(0, |at| at + 1);
        if stable > stream.committed_len {
            let source = &stream.text[stream.committed_len..stable];
            let lines = render_open(source, Some(&run), &|text| render(text, width));
            if lines.len() > stream.open_rows {
                let out = batch(stream, source, lines.clone());
                stream.open_rows = lines.len();
                stream.open_written_len = stable;
                return out;
            }
        }
    }
    Batch::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::transcript::blocks::render_plain;

    /// Test renderer: plain wrapped text.
    fn render_marked(source: &str, width: usize) -> Vec<String> {
        render_plain(source, width)
    }

    const W: usize = 40;

    fn block<'a>(id: &'a str, text: &'a str) -> TextBlock<'a> {
        TextBlock { id, text }
    }

    fn plan(planner: &mut StreamPlanner, live: &[TextBlock], settled: &[TextBlock]) -> Plan {
        planner.plan(1, live, settled, W, &render_marked)
    }

    fn text_of(batches: &[Batch]) -> Vec<String> {
        batches
            .iter()
            .flat_map(|b| b.lines.iter().map(|l| l.trim().to_owned()))
            .collect()
    }

    #[test]
    fn only_closed_blocks_stream_out_and_only_once() {
        let mut p = StreamPlanner::new();
        assert!(
            plan(&mut p, &[block("a", "First para")], &[])
                .active
                .is_empty()
        );
        let out = plan(&mut p, &[block("a", "First para\n\nSecond")], &[]);
        assert_eq!(text_of(&out.active), vec!["First para"]);
        let again = plan(&mut p, &[block("a", "First para\n\nSecond")], &[]);
        assert!(again.active.is_empty());
        let out = plan(&mut p, &[block("a", "First para\n\nSecond\n\nThird")], &[]);
        assert_eq!(text_of(&out.active), vec!["Second"]);
    }

    #[test]
    fn an_open_fence_writes_its_finished_lines_as_they_come() {
        let mut p = StreamPlanner::new();
        let fence = "Intro\n\n```rust\nfn a() {}\nfn b";
        let out = plan(&mut p, &[block("a", fence)], &[]);
        assert_eq!(text_of(&out.active), vec!["Intro"]);
        let out = plan(&mut p, &[block("a", fence)], &[]);
        assert_eq!(text_of(&out.active), vec!["```rust", "fn a() {}"]);
        assert!(!out.active[0].continues);
        assert_eq!(p.pending("a").map(|pending| pending.written), Some(2));
        let more = "Intro\n\n```rust\nfn a() {}\nfn b() {}\n";
        let out = plan(&mut p, &[block("a", more)], &[]);
        assert_eq!(text_of(&out.active), vec!["fn b() {}"]);
        assert!(out.active[0].continues);
        let source = out.active[0].source.as_ref().unwrap();
        assert_eq!(source.text, "```rust\nfn a() {}\nfn b() {}\n");
        let done = "Intro\n\n```rust\nfn a() {}\nfn b() {}\n```";
        let out = plan(&mut p, &[], &[block("msg", done)]);
        let batch = out.finalized.get("msg").expect("finalized");
        assert!(batch.continues);
        assert_eq!(text_of(std::slice::from_ref(batch)), vec!["```"]);
    }

    #[test]
    fn a_diagram_fence_waits_for_its_whole_source() {
        let mut p = StreamPlanner::new();
        let open = "```mermaid\nflowchart LR\nA --> B\n";
        assert!(plan(&mut p, &[block("a", open)], &[]).active.is_empty());
        let pending = p.pending("a").expect("live");
        assert_eq!((pending.written, pending.open_fence), (0, None));
        assert!(pending.diagram);
    }

    #[test]
    fn an_answer_cut_off_inside_a_fence_closes_it() {
        let mut p = StreamPlanner::new();
        let cut = "```prolog\nfib(0, 0).\nfib(N, F) :- N >";
        plan(&mut p, &[block("a", cut)], &[]);
        let out = plan(&mut p, &[], &[block("msg", cut)]);
        let batch = out.finalized.get("msg").expect("finalized");
        assert_eq!(
            text_of(std::slice::from_ref(batch)),
            vec!["fib(N, F) :- N >", "```"]
        );
        assert!(batch.source.as_ref().unwrap().text.ends_with("N >\n```"));
    }

    #[test]
    fn settling_writes_only_the_remainder() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("live", "One.\n\nTwo")], &[]);
        let out = plan(&mut p, &[], &[block("msg", "One.\n\nTwo\n\nThree.")]);
        let batch = out.finalized.get("msg").expect("finalized");
        assert_eq!(
            text_of(std::slice::from_ref(batch)),
            vec!["Two", "", "Three."]
        );
    }

    #[test]
    fn a_parked_stream_waits_for_its_twin() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("live", "A.\n\nB")], &[]);
        let out = plan(&mut p, &[], &[]);
        assert!(out.finalized.is_empty() && out.active.is_empty());
        let out = plan(&mut p, &[], &[block("msg", "A.\n\nB")]);
        assert!(out.finalized.contains_key("msg"));
        assert!(
            !text_of(&[out.finalized["msg"].clone()])
                .iter()
                .any(|l| l.contains("A."))
        );
    }

    #[test]
    fn a_stream_that_never_wrote_anything_takes_the_normal_path() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("live", "short")], &[]);
        let out = plan(&mut p, &[], &[block("msg", "short")]);
        assert!(
            out.finalized.is_empty(),
            "the settled block commits whole elsewhere"
        );
    }

    #[test]
    fn a_reidentified_stream_keeps_its_watermark() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("old", "Done.\n\nMore")], &[]);
        let out = plan(&mut p, &[block("new", "Done.\n\nMore\n\nEven more")], &[]);
        let rows = text_of(&out.active);
        assert!(!rows.iter().any(|l| l.contains("Done.")), "{rows:?}");
        assert!(rows.iter().any(|l| l.contains("More")));
    }

    #[test]
    fn a_new_session_revision_forgets_everything() {
        let mut p = StreamPlanner::new();
        p.plan(1, &[block("a", "X.\n\nY")], &[], W, &render_marked);
        let out = p.plan(2, &[block("a", "X.\n\nY")], &[], W, &render_marked);
        assert_eq!(text_of(&out.active).len(), 1, "committed again from zero");
    }

    /// Two answers with identical text in one session, each streamed and
    /// settled under its own row id the way `App::transcript` drives the
    /// planner and the commit state: each answer goes out exactly once.
    #[test]
    fn identical_answers_in_sequence_commit_once_each() {
        use crate::ui::transcript::commit::CommitState;

        let mut answer = String::from("## Heading\n\n");
        for i in 1..=40 {
            answer.push_str(&format!("- item {i}\n"));
        }
        answer.push_str("\nDone.");

        let mut planner = StreamPlanner::new();
        let mut commits = CommitState::default();
        let mut settled: Vec<&str> = Vec::new();
        let mut written: Vec<String> = Vec::new();
        let mut frame = |live: &[TextBlock], settled: &[&str], written: &mut Vec<String>| {
            let ids: Vec<String> = settled.iter().map(|id| id.to_string()).collect();
            let fresh = commits.plan(&ids).fresh;
            let unwritten: Vec<TextBlock> = settled
                .iter()
                .filter(|id| fresh.iter().any(|f| f == *id))
                .map(|id| block(id, &answer))
                .collect();
            let mut plan = planner.plan(1, live, &unwritten, W, &render_marked);
            for id in fresh {
                let lines = match plan.finalized.remove(&id) {
                    Some(batch) => batch.lines,
                    None => render_marked(&answer, W),
                };
                written.extend(lines);
            }
            assert!(plan.finalized.is_empty(), "a remainder had no fresh row");
            for batch in plan.active {
                written.extend(batch.lines);
            }
        };

        for id in ["assistant-r1", "assistant-r2"] {
            for end in answer.char_indices().map(|(i, c)| i + c.len_utf8()) {
                frame(&[block(id, &answer[..end])], &settled, &mut written);
            }
            // The model output ends: the same row flips to a settled answer.
            settled.push(id);
            frame(&[], &settled, &mut written);
            frame(&[], &settled, &mut written);
        }

        for phrase in ["Heading", "item 1", "item 40", "Done."] {
            let count = written
                .iter()
                .filter(|l| l.trim().ends_with(phrase))
                .count();
            assert_eq!(count, 2, "{phrase:?} once per answer: {written:#?}");
        }
    }

    /// The whole path: a streamed answer fed one character at a time through
    /// the planner and the screen leaves every block in scrollback exactly
    /// once, in order, and the unclosed tail only in the live region.
    #[test]
    fn character_stream_commits_each_block_once_through_the_screen() {
        use crate::ui::render::testterm::Emu;
        use crate::ui::render::{Frame, Screen};

        let answer = "## Title\n\nFirst paragraph here.\n\n- one\n- two\n\n```ts\nlet x = 1;\n```\n\nLast line.";
        let (cols, rows) = (50u16, 14u16);
        let mut screen = Screen::new((cols, rows), true);
        let mut emu = Emu::new(cols as usize, rows as usize);
        let width = cols as usize - 3;
        let mut planner = StreamPlanner::new();
        let mut live_text = String::new();

        let step = |planner: &mut StreamPlanner,
                    live: &[TextBlock],
                    settled: &[TextBlock],
                    emu: &mut Emu,
                    screen: &mut Screen| {
            let plan = planner.plan(1, live, settled, width, &render_marked);
            let mut commits: Vec<String> = Vec::new();
            for (_, batch) in plan.finalized {
                commits.push(batch.lines.join("\n"));
            }
            for batch in plan.active {
                commits.push(batch.lines.join("\n"));
            }
            let mut tail = Vec::new();
            for block in live {
                if let Some(Pending { text: rest, .. }) = planner.pending(block.id) {
                    tail.extend(rest.lines().map(|l| format!("~{l}")));
                }
            }
            tail.push("composer".to_owned());
            let frame = Frame {
                commits,
                live: tail,
                cursor: None,
                ..Frame::default()
            };
            emu.feed(&screen.render(&frame, (cols, rows)));
        };

        step(&mut planner, &[], &[], &mut emu, &mut screen);
        for ch in answer.chars() {
            live_text.push(ch);
            step(
                &mut planner,
                &[block("s", &live_text)],
                &[],
                &mut emu,
                &mut screen,
            );
        }
        step(
            &mut planner,
            &[],
            &[block("s", answer)],
            &mut emu,
            &mut screen,
        );

        let transcript = emu.transcript();
        for phrase in [
            "Title",
            "First paragraph here.",
            "one",
            "two",
            "let x = 1;",
            "Last line.",
        ] {
            let count = transcript
                .iter()
                .filter(|l| l.contains(phrase) && !l.starts_with('~'))
                .count();
            assert_eq!(
                count, 1,
                "{phrase:?} must be committed exactly once: {transcript:#?}"
            );
        }
        let positions: Vec<usize> = [
            "Title",
            "First paragraph here.",
            "one",
            "let x = 1;",
            "Last line.",
        ]
        .iter()
        .map(|p| transcript.iter().position(|l| l.contains(p)).unwrap())
        .collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");
        assert!(!emu.rows_text().iter().any(|r| r.starts_with('~')));
    }
}
