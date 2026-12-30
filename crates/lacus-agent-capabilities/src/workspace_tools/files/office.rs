//! The text of Word, Excel and PowerPoint files (Office Open XML) for `read`:
//! a document's paragraphs and tables, a workbook's sheets as rows of cells,
//! a presentation's slides with their notes. Each file is a zip of XML parts;
//! a part that inflates past its budget refuses the file instead of filling
//! memory.

use quick_xml::{
    Reader, XmlVersion,
    events::{BytesStart, Event},
};
use std::{
    collections::HashMap,
    io::{Cursor, Read, Seek},
    sync::Arc,
};

/// A larger Word, Excel or PowerPoint file is refused before it is read into
/// memory.
pub(super) const OFFICE_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// How an Office Open XML file starts: the first entry of a zip.
pub(super) const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
/// One XML part's inflated size limit.
const PART_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Relationship XML (`*.rels`) inflated size limit: relationship manifests are
/// small metadata files and are also read during extension sniffing.
const RELS_MAX_BYTES: u64 = 1024 * 1024;
/// The inflated bytes all parts of one file may take together.
const TOTAL_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// The most text one file's lines hold. The empty cells between a sheet's
/// filled ones, and a table's missing cells, are written out, so a small
/// file can describe far more text than it holds; past this the rest is left
/// out, and a last line says so.
const TEXT_MAX_BYTES: usize = 64 * 1024 * 1024;
/// The highest counter a letter list writes as letters (`zzz…`, thirty of
/// them); past it the number is written in digits.
const LETTER_MAX: u64 = 26 * 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Office {
    Word,
    Excel,
    PowerPoint,
}

impl Office {
    /// The format an extension names; macro-enabled files and templates share
    /// their format's layout.
    pub(super) fn from_extension(extension: &str) -> Option<Self> {
        Some(match extension {
            "docx" | "docm" | "dotx" | "dotm" => Self::Word,
            "xlsx" | "xlsm" | "xltx" | "xltm" => Self::Excel,
            "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" => Self::PowerPoint,
            _ => return None,
        })
    }

    pub(super) fn kind(self) -> &'static str {
        match self {
            Self::Word => "docx",
            Self::Excel => "xlsx",
            Self::PowerPoint => "pptx",
        }
    }

    pub(super) fn noun(self) -> &'static str {
        match self {
            Self::Word => "Word document",
            Self::Excel => "Excel workbook",
            Self::PowerPoint => "PowerPoint presentation",
        }
    }

    /// What `OfficeText::units` counts.
    pub(super) fn unit(self) -> &'static str {
        match self {
            Self::Word => "paragraphs",
            Self::Excel => "sheets",
            Self::PowerPoint => "slides",
        }
    }
}

/// A file's text as lines; `units` counts its paragraphs, sheets or slides.
pub(super) struct OfficeText {
    pub(super) lines: Vec<String>,
    pub(super) units: usize,
    /// Whether any line carries the file's own text, not only a marker.
    pub(super) has_text: bool,
}

/// The extension that names the kind of Office file `bytes` are, `docx`,
/// `xlsx` or `pptx`, by the folder of the main part its package names; None
/// when they are not one.
pub fn office_extension(bytes: &[u8]) -> Option<&'static str> {
    if !bytes.starts_with(ZIP_MAGIC) {
        return None;
    }
    office_extension_from_reader(Cursor::new(bytes))
}

/// Sniffs whether a seekable ZIP stream is an Office Open XML package by
/// reading only the ZIP Central Directory and `_rels/.rels` (bounded by
/// `RELS_MAX_BYTES`), avoiding full-file allocation for non-Office ZIP archives.
pub(super) fn office_extension_from_reader<R: Read + Seek>(reader: R) -> Option<&'static str> {
    let main = Package::open_reader(reader)
        .ok()?
        .related("", "officeDocument")
        .ok()??;
    let office = match main.split('/').next()? {
        "word" => Office::Word,
        "xl" => Office::Excel,
        "ppt" => Office::PowerPoint,
        _ => return None,
    };
    Some(office.kind())
}

pub(super) fn extract(office: Office, bytes: &[u8]) -> Result<OfficeText, String> {
    let mut package = Package::open(bytes)?;
    match office {
        Office::Word => word(&mut package),
        Office::Excel => excel(&mut package),
        Office::PowerPoint => powerpoint(&mut package),
    }
}

struct Package<R: Read + Seek> {
    archive: zip::ZipArchive<R>,
    inflated: u64,
}

impl<'a> Package<Cursor<&'a [u8]>> {
    fn open(bytes: &'a [u8]) -> Result<Self, String> {
        Self::open_reader(Cursor::new(bytes))
    }
}

impl<R: Read + Seek> Package<R> {
    fn open_reader(reader: R) -> Result<Self, String> {
        let archive =
            zip::ZipArchive::new(reader).map_err(|_| "it is not a valid Office file".to_owned())?;
        Ok(Self {
            archive,
            inflated: 0,
        })
    }

    /// A part's text by its name in the package, which ignores case as part
    /// names do; None when it is absent.
    fn part(&mut self, name: &str) -> Result<Option<String>, String> {
        self.part_with_limit(name, PART_MAX_BYTES)
    }

    fn part_with_limit(&mut self, name: &str, max_bytes: u64) -> Result<Option<String>, String> {
        let index = self.archive.index_for_name(name).or_else(|| {
            self.archive
                .file_names()
                .position(|found| found.is_ok_and(|found| found.eq_ignore_ascii_case(name)))
        });
        let Some(index) = index else {
            return Ok(None);
        };
        let Ok(file) = self.archive.by_index(index) else {
            return Err(format!("its part {name} could not be read"));
        };
        let budget = max_bytes.min(TOTAL_MAX_BYTES - self.inflated);
        let mut bytes = Vec::new();
        file.take(budget + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| format!("its part {name} could not be inflated"))?;
        if bytes.len() as u64 > budget {
            return Err("it inflates past the size read accepts".to_owned());
        }
        self.inflated += bytes.len() as u64;
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| format!("its part {name} is not UTF-8 XML"))
    }

    /// A part's relationships: the parts it refers to, and its links out of
    /// the package.
    fn relationships(&mut self, part: &str) -> Result<Relationships, String> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let rels = if dir.is_empty() {
            format!("_rels/{file}.rels")
        } else {
            format!("{dir}/_rels/{file}.rels")
        };
        let mut found = Relationships::default();
        let Some(xml) = self.part_with_limit(&rels, RELS_MAX_BYTES)? else {
            return Ok(found);
        };
        walk(&xml, |step| {
            if let Step::Open(element) = step
                && element.local_name().as_ref() == "Relationship"
                && let (Some(id), Some(target)) = (attr(element, "Id"), attr(element, "Target"))
            {
                let kind = attr(element, "Type").unwrap_or_default();
                if attr(element, "TargetMode").as_deref() == Some("External") {
                    if kind.ends_with("/hyperlink") {
                        found.links.insert(id, target);
                    }
                } else {
                    found.parts.insert(id, (kind, join(dir, &target)));
                }
            }
        })?;
        Ok(found)
    }

    /// The target of a relationship of `part` whose type ends with `/kind`.
    fn related(&mut self, part: &str, kind: &str) -> Result<Option<String>, String> {
        Ok(self.relationships(part)?.target(kind))
    }

    /// The package's main part, as its root relationships name it.
    fn main_part(&mut self, fallback: &str) -> Result<String, String> {
        Ok(self
            .related("", "officeDocument")?
            .unwrap_or_else(|| fallback.to_owned()))
    }
}

/// A part's relationships by id.
#[derive(Default)]
struct Relationships {
    /// The parts of the package it refers to: each one's type and name.
    parts: HashMap<String, (String, String)>,
    /// The addresses its hyperlinks lead to outside the package.
    links: HashMap<String, String>,
}

impl Relationships {
    /// The target of the relationship whose type ends with `/kind`, the one
    /// with the lowest id when several do.
    fn target(&self, kind: &str) -> Option<String> {
        let suffix = format!("/{kind}");
        self.parts
            .iter()
            .filter(|(_, (found, _))| found.ends_with(&suffix))
            .min_by(|(left, _), (right, _)| {
                (left.len(), left.as_str()).cmp(&(right.len(), right.as_str()))
            })
            .map(|(_, (_, target))| target.clone())
    }

    /// The part a relationship id names.
    fn part(&self, id: &str) -> Option<String> {
        self.parts.get(id).map(|(_, target)| target.clone())
    }
}

/// A run of text that `[...](address)` links, once the link's text is known:
/// its address and where its text starts.
fn close_link(text: &mut String, link: Option<(String, usize)>) {
    if let Some((address, start)) = link
        && text
            .get(start..)
            .is_some_and(|linked| !linked.trim().is_empty())
    {
        text.insert(start, '[');
        text.push_str("](");
        text.push_str(&address);
        text.push(')');
    }
}

/// `target` resolved against `dir`, the directory of the part it is relative
/// to; a target from the package root starts with `/`.
fn join(dir: &str, target: &str) -> String {
    let mut segments: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        dir.split('/')
            .filter(|segment| !segment.is_empty())
            .collect()
    };
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    segments.join("/")
}

enum Step<'s, 'x> {
    Open(&'s BytesStart<'x>),
    Close(&'s str),
    Text(&'s str),
}

/// Visits `xml` in document order; an empty element opens and closes.
fn walk(xml: &str, mut visit: impl FnMut(Step<'_, '_>)) -> Result<(), String> {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader
            .read_event()
            .map_err(|_| "its XML is malformed".to_owned())?
        {
            Event::Start(element) => visit(Step::Open(&element)),
            Event::Empty(element) => {
                visit(Step::Open(&element));
                visit(Step::Close(element.local_name().as_ref()));
            }
            Event::End(element) => visit(Step::Close(element.local_name().as_ref())),
            Event::Text(text) => visit(Step::Text(&text.xml10_content())),
            Event::CData(data) => visit(Step::Text(&data.xml10_content())),
            Event::GeneralRef(reference) => {
                let character = if reference.is_char_ref() {
                    reference.resolve_char_ref().ok().flatten()
                } else {
                    match reference.xml10_content().as_ref() {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ => None,
                    }
                };
                if let Some(character) = character {
                    visit(Step::Text(character.encode_utf8(&mut [0; 4])));
                }
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// An attribute by its local name, the first that has one.
fn attr(element: &BytesStart<'_>, name: &str) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|attribute| attribute.key.local_name().as_ref() == name)
        .and_then(|attribute| {
            attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned())
        })
}

/// The `r:id` of an element: an `id` in a namespace, where an unprefixed
/// `id` is the element's own number.
fn relationship_id(element: &BytesStart<'_>) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|attribute| {
            attribute.key.local_name().as_ref() == "id" && attribute.key.prefix().is_some()
        })
        .and_then(|attribute| {
            attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned())
        })
}

/// Lines with runs of blank lines folded to one and none at either end, up
/// to [`TEXT_MAX_BYTES`] of text.
#[derive(Default)]
struct Lines {
    lines: Vec<String>,
    bytes: usize,
    full: bool,
}

impl Lines {
    fn push(&mut self, line: impl Into<String>) {
        if self.full {
            return;
        }
        let line = line.into();
        let line = line.trim_end();
        if line.trim().is_empty() {
            // A blank line still adds its line break to the text.
            if self.lines.last().is_some_and(|last| !last.is_empty()) {
                if self.bytes >= TEXT_MAX_BYTES {
                    self.full = true;
                } else {
                    self.bytes += 1;
                    self.lines.push(String::new());
                }
            }
        } else if self.bytes + line.len() > TEXT_MAX_BYTES {
            self.full = true;
        } else {
            self.bytes += line.len() + 1;
            self.lines.push(line.to_owned());
        }
    }

    /// Whether the text reached [`TEXT_MAX_BYTES`]: what follows is left out.
    fn full(&self) -> bool {
        self.full
    }

    fn remaining_bytes(&self) -> usize {
        TEXT_MAX_BYTES.saturating_sub(self.bytes)
    }

    fn mark_full(&mut self) {
        self.full = true;
    }

    fn finish(mut self) -> Vec<String> {
        while self.lines.last().is_some_and(String::is_empty) {
            self.lines.pop();
        }
        if self.full {
            self.lines.push(format!(
                "[The rest of the file is not shown: its text passes {} MB]",
                TEXT_MAX_BYTES / (1024 * 1024)
            ));
        }
        self.lines
    }
}

/// Rows of cells as a Markdown table, the first row its header.
fn table_lines(rows: &[Vec<String>], lines: &mut Lines) {
    let rows: Vec<&Vec<String>> = rows.iter().filter(|row| !row.is_empty()).collect();
    let width = rows.iter().map(|row| row.len()).max().unwrap_or(0);
    if width == 0 {
        return;
    }
    lines.push("");
    for (index, row) in rows.iter().enumerate() {
        if lines.full() {
            return;
        }
        let cells: Vec<String> = (0..width)
            .map(|column| {
                row.get(column)
                    .map(|cell| {
                        cell.split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .replace('|', "\\|")
                    })
                    .unwrap_or_default()
            })
            .collect();
        lines.push(format!("| {} |", cells.join(" | ")));
        if index == 0 {
            lines.push(format!("|{}", " --- |".repeat(width)));
        }
    }
    lines.push("");
}

/// A table being read: its rows, each a list of cell texts.
#[derive(Default)]
struct Table {
    rows: Vec<Vec<String>>,
}

impl Table {
    fn cell(&mut self) -> Option<&mut String> {
        self.rows.last_mut().and_then(|row| row.last_mut())
    }

    /// The table folded into one cell of the table around it.
    fn flattened(&self) -> String {
        self.rows
            .iter()
            .map(|row| row.join(" / "))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// Counts the elements opened inside one whose content is left out, so
/// nothing under it is read: `mc:Fallback`, which repeats the `mc:Choice`
/// beside it, and those a format names.
struct Skip {
    names: &'static [&'static str],
    depth: usize,
}

impl Skip {
    fn new(names: &'static [&'static str]) -> Self {
        Self { names, depth: 0 }
    }

    /// Whether this step is inside a skipped element, counting it.
    fn skips(&mut self, step: &Step<'_, '_>) -> bool {
        match step {
            Step::Open(element)
                if self.depth > 0 || self.names.contains(&element.local_name().as_ref()) =>
            {
                self.depth += 1;
                true
            }
            Step::Close(_) if self.depth > 0 => {
                self.depth -= 1;
                true
            }
            Step::Text(_) => self.depth > 0,
            _ => false,
        }
    }
}

/// A paragraph being read and what its own properties say.
#[derive(Default)]
struct Paragraph {
    text: String,
    style: Option<String>,
    /// Its own outline level, over its style's.
    outline: Option<usize>,
    /// Its own numbering instance (`numId`) and level, over its style's.
    num: Option<String>,
    level: Option<usize>,
    /// The hyperlink being read: its address and where its text starts.
    link: Option<(String, usize)>,
}

/// How a paragraph shows: a heading of a level, a list item of a level with
/// its label, or neither.
struct Shape {
    heading: Option<usize>,
    item: Option<(String, usize)>,
}

fn word(package: &mut Package<Cursor<&[u8]>>) -> Result<OfficeText, String> {
    let document = package.main_part("word/document.xml")?;
    let xml = package
        .part(&document)?
        .ok_or_else(|| "it has no document body".to_owned())?;
    let relationships = package.relationships(&document)?;
    let styles = match relationships.target("styles") {
        Some(part) => word_styles(package, &part)?,
        None => HashMap::new(),
    };
    let mut numbering = match relationships.target("numbering") {
        Some(part) => Numbering::read(package, &part)?,
        None => Numbering::default(),
    };
    let mut lines = Lines::default();
    let mut paragraphs: Vec<Paragraph> = Vec::new();
    // Each open table with the number of paragraphs open around it: the
    // paragraphs of its cells are one deeper.
    let mut tables: Vec<(Table, usize)> = Vec::new();
    // Deleted and moved-away text, and the properties a revision replaced.
    let mut skip = Skip::new(&["Fallback", "del", "moveFrom", "pPrChange"]);
    let (mut text, mut runs, mut count) = (false, 0usize, 0usize);
    walk(&xml, |step| {
        if skip.skips(&step) {
            return;
        }
        match step {
            Step::Open(element) => {
                let paragraph = paragraphs.last_mut();
                match element.local_name().as_ref() {
                    "p" => paragraphs.push(Paragraph::default()),
                    "r" => runs += 1,
                    "t" => text = true,
                    "tab" | "ptab" if runs > 0 => push_text(&mut paragraphs, "\t"),
                    "br" | "cr" if runs > 0 => push_text(&mut paragraphs, "\n"),
                    "noBreakHyphen" if runs > 0 => push_text(&mut paragraphs, "-"),
                    "hyperlink" => {
                        if let Some(paragraph) = paragraph {
                            paragraph.link = relationship_id(element)
                                .and_then(|id| relationships.links.get(&id).cloned())
                                .map(|address| (address, paragraph.text.len()));
                        }
                    }
                    "pStyle" => {
                        if let Some(paragraph) = paragraph {
                            paragraph.style = attr(element, "val");
                        }
                    }
                    "outlineLvl" => {
                        if let Some(paragraph) = paragraph {
                            paragraph.outline = attr(element, "val").and_then(|v| v.parse().ok());
                        }
                    }
                    "numId" => {
                        if let Some(paragraph) = paragraph {
                            paragraph.num = attr(element, "val");
                        }
                    }
                    "ilvl" => {
                        if let Some(paragraph) = paragraph {
                            paragraph.level = attr(element, "val").and_then(|v| v.parse().ok());
                        }
                    }
                    "tbl" => tables.push((Table::default(), paragraphs.len())),
                    "tr" => {
                        if let Some((table, _)) = tables.last_mut() {
                            table.rows.push(Vec::new());
                        }
                    }
                    "tc" => {
                        if let Some(row) = tables
                            .last_mut()
                            .and_then(|(table, _)| table.rows.last_mut())
                        {
                            row.push(String::new());
                        }
                    }
                    _ => {}
                }
            }
            Step::Text(content) => {
                if text {
                    push_text(&mut paragraphs, content);
                }
            }
            Step::Close(name) => match name {
                "t" => text = false,
                "r" => runs = runs.saturating_sub(1),
                "hyperlink" => {
                    if let Some(paragraph) = paragraphs.last_mut() {
                        close_link(&mut paragraph.text, paragraph.link.take());
                    }
                }
                "p" => {
                    let Some(paragraph) = paragraphs.pop() else {
                        return;
                    };
                    // A numbered paragraph counts even when empty, as Word
                    // numbers it.
                    let shape = paragraph_shape(&paragraph, &styles, &mut numbering);
                    let content = paragraph.text.trim();
                    if !content.is_empty() {
                        count += 1;
                    }
                    // A cell's paragraphs join into the cell; a text box's
                    // stand on their own before the paragraph holding it.
                    if let Some((table, depth)) = tables.last_mut()
                        && *depth == paragraphs.len()
                        && let Some(cell) = table.cell()
                    {
                        if content.is_empty() {
                            return;
                        }
                        if !cell.is_empty() {
                            cell.push(' ');
                        }
                        if let Some((label, _)) = shape.item.filter(|(label, _)| !label.is_empty())
                        {
                            cell.push_str(&label);
                            cell.push(' ');
                        }
                        cell.push_str(content);
                        return;
                    }
                    emit_paragraph(&paragraph.text, shape, &mut lines);
                }
                "tbl" => {
                    let Some((table, _)) = tables.pop() else {
                        return;
                    };
                    match tables.last_mut().and_then(|(around, _)| around.cell()) {
                        Some(cell) => cell.push_str(&table.flattened()),
                        None => table_lines(&table.rows, &mut lines),
                    }
                }
                _ => {}
            },
        }
    })?;
    let lines = lines.finish();
    Ok(OfficeText {
        has_text: !lines.is_empty(),
        lines,
        units: count,
    })
}

fn push_text(paragraphs: &mut [Paragraph], text: &str) {
    if let Some(paragraph) = paragraphs.last_mut() {
        paragraph.text.push_str(text);
    }
}

/// Whether a paragraph is a heading or a list item, by its own properties
/// and then its style's, advancing the list's numbering.
fn paragraph_shape(
    paragraph: &Paragraph,
    styles: &HashMap<String, WordStyle>,
    numbering: &mut Numbering,
) -> Shape {
    let style = paragraph.style.as_ref().and_then(|id| styles.get(id));
    let heading = match paragraph.outline {
        Some(outline) => (outline < 9).then_some(outline + 1),
        None => style.and_then(|style| style.heading),
    };
    // A paragraph's own `numId` 0 takes its style's numbering away.
    let num = paragraph
        .num
        .as_deref()
        .or_else(|| style.and_then(|style| style.num.as_deref()))
        .filter(|num| *num != "0");
    let item = num.map(|num| {
        let level = paragraph
            .level
            .or_else(|| style.and_then(|style| style.level))
            .or_else(|| {
                paragraph
                    .style
                    .as_deref()
                    .and_then(|id| numbering.styled_level(num, id))
            })
            .unwrap_or(0)
            .min(8);
        (numbering.next(num, level), level)
    });
    Shape { heading, item }
}

fn emit_paragraph(text: &str, shape: Shape, lines: &mut Lines) {
    let mut parts = text.split('\n');
    let first = parts.next().unwrap_or_default();
    if text.trim().is_empty() {
        return;
    }
    match shape {
        Shape {
            heading: Some(level),
            item,
        } => {
            // A numbered heading keeps its number; a bullet is left off.
            let label = item
                .map(|(label, _)| label)
                .filter(|label| !label.is_empty() && label != "-")
                .map(|label| format!("{label} "))
                .unwrap_or_default();
            lines.push("");
            lines.push(format!(
                "{} {label}{}",
                "#".repeat(level.clamp(1, 6)),
                first.trim()
            ));
            for line in parts {
                lines.push(line);
            }
            lines.push("");
        }
        Shape {
            heading: None,
            item: Some((label, level)),
        } => {
            let label = if label.is_empty() {
                String::new()
            } else {
                format!("{label} ")
            };
            lines.push(format!("{}{label}{}", "  ".repeat(level), first.trim()));
            for line in parts {
                lines.push(line);
            }
        }
        Shape { .. } => {
            lines.push("");
            lines.push(first);
            for line in parts {
                lines.push(line);
            }
            lines.push("");
        }
    }
}

/// What a paragraph style gives the paragraphs that use it.
#[derive(Default)]
struct WordStyle {
    /// The heading level of a style named `heading N` or `Title`, or one
    /// with an outline level.
    heading: Option<usize>,
    /// The numbering instance the style puts its paragraphs in, as
    /// `List Bullet` or a numbered heading does, and at which level.
    num: Option<String>,
    level: Option<usize>,
}

/// Paragraph styles by id that make a heading or a list item.
fn word_styles(
    package: &mut Package<Cursor<&[u8]>>,
    part: &str,
) -> Result<HashMap<String, WordStyle>, String> {
    let mut styles = HashMap::new();
    let Some(xml) = package.part(part)? else {
        return Ok(styles);
    };
    let mut style: Option<(String, WordStyle)> = None;
    walk(&xml, |step| match step {
        Step::Open(element) => {
            let Some((_, found)) = style.as_mut() else {
                if element.local_name().as_ref() == "style"
                    && attr(element, "type").as_deref() == Some("paragraph")
                {
                    style = attr(element, "styleId").map(|id| (id, WordStyle::default()));
                }
                return;
            };
            match element.local_name().as_ref() {
                "name" => {
                    let name = attr(element, "val").unwrap_or_default().to_lowercase();
                    if name == "title" {
                        found.heading = Some(1);
                    } else if let Some(level) = name
                        .strip_prefix("heading ")
                        .and_then(|level| level.parse::<usize>().ok())
                    {
                        found.heading = Some(level.clamp(1, 9));
                    }
                }
                "outlineLvl" => {
                    if let Some(outline) =
                        attr(element, "val").and_then(|value| value.parse::<usize>().ok())
                        && outline < 9
                    {
                        found.heading.get_or_insert(outline + 1);
                    }
                }
                "numId" => found.num = attr(element, "val"),
                "ilvl" => found.level = attr(element, "val").and_then(|v| v.parse().ok()),
                _ => {}
            }
        }
        Step::Close("style") => {
            if let Some((id, found)) = style.take()
                && (found.heading.is_some() || found.num.is_some())
            {
                styles.insert(id, found);
            }
        }
        _ => {}
    })?;
    Ok(styles)
}

/// One level of a list definition.
#[derive(Clone, Default)]
struct NumberLevel {
    start: u64,
    /// `numFmt`: `decimal`, `lowerLetter`, `bullet`, `chineseCounting`...
    format: String,
    /// `lvlText`, where `%1` to `%9` stand for the levels' numbers.
    text: String,
    /// The paragraph style that puts a paragraph at this level.
    style: Option<String>,
}

/// A document's lists: their definitions, and the counters a read advances
/// paragraph by paragraph. Word counts on through every instance of one
/// definition; an instance that overrides a level's start restarts it.
#[derive(Default)]
struct Numbering {
    /// Each abstract definition's levels.
    definitions: HashMap<String, Vec<NumberLevel>>,
    /// A definition that takes its levels from the one a numbering style
    /// links: the style's name for each.
    uses: HashMap<String, String>,
    links: HashMap<String, String>,
    /// Each instance's definition and the levels whose start it overrides.
    instances: HashMap<String, (String, HashMap<usize, u64>)>,
    /// Each definition's counters and the instance that last advanced them.
    counters: HashMap<String, ([Option<u64>; 9], String)>,
}

impl Numbering {
    fn read(package: &mut Package<Cursor<&[u8]>>, part: &str) -> Result<Self, String> {
        let mut numbering = Self::default();
        let Some(xml) = package.part(part)? else {
            return Ok(numbering);
        };
        let mut definition: Option<String> = None;
        let mut level: Option<(usize, NumberLevel)> = None;
        let mut instance: Option<(String, String, HashMap<usize, u64>)> = None;
        let mut overridden: Option<usize> = None;
        walk(&xml, |step| match step {
            Step::Open(element) => {
                let value = || attr(element, "val");
                match element.local_name().as_ref() {
                    "abstractNum" => definition = attr(element, "abstractNumId"),
                    "num" => {
                        instance =
                            attr(element, "numId").map(|id| (id, String::new(), HashMap::new()));
                    }
                    "lvl" if instance.is_none() => {
                        level = attr(element, "ilvl")
                            .and_then(|index| index.parse::<usize>().ok())
                            .filter(|index| *index < 9)
                            .map(|index| (index, NumberLevel::default()));
                    }
                    "start" => {
                        if let Some((_, level)) = level.as_mut() {
                            level.start = value().and_then(|v| v.parse().ok()).unwrap_or(0);
                        }
                    }
                    "numFmt" => {
                        if let Some((_, level)) = level.as_mut() {
                            level.format = value().unwrap_or_default();
                        }
                    }
                    "lvlText" => {
                        if let Some((_, level)) = level.as_mut() {
                            level.text = value().unwrap_or_default();
                        }
                    }
                    "pStyle" => {
                        if let Some((_, level)) = level.as_mut() {
                            level.style = value();
                        }
                    }
                    "numStyleLink" => {
                        if let (Some(id), Some(name)) = (definition.clone(), value()) {
                            numbering.uses.insert(id, name);
                        }
                    }
                    "styleLink" => {
                        if let (Some(id), Some(name)) = (definition.clone(), value()) {
                            numbering.links.insert(name, id);
                        }
                    }
                    "abstractNumId" => {
                        if let (Some((_, of, _)), Some(id)) = (instance.as_mut(), value()) {
                            *of = id;
                        }
                    }
                    "lvlOverride" => {
                        overridden = attr(element, "ilvl").and_then(|v| v.parse().ok());
                    }
                    "startOverride" => {
                        if let (Some((_, _, starts)), Some(index), Some(start)) = (
                            instance.as_mut(),
                            overridden,
                            value().and_then(|v| v.parse().ok()),
                        ) {
                            starts.insert(index, start);
                        }
                    }
                    _ => {}
                }
            }
            Step::Close(name) => match name {
                "lvl" => {
                    if let (Some(id), Some((index, found))) = (definition.as_ref(), level.take()) {
                        let levels = numbering.definitions.entry(id.clone()).or_default();
                        if levels.len() <= index {
                            levels.resize(index + 1, NumberLevel::default());
                        }
                        levels[index] = found;
                    }
                }
                "abstractNum" => definition = None,
                "lvlOverride" => overridden = None,
                "num" => {
                    if let Some((id, of, starts)) = instance.take() {
                        numbering.instances.insert(id, (of, starts));
                    }
                }
                _ => {}
            },
            Step::Text(_) => {}
        })?;
        Ok(numbering)
    }

    /// The definition whose levels an instance's paragraphs follow.
    fn definition(&self, num: &str) -> Option<&str> {
        let (definition, _) = self.instances.get(num)?;
        match self.definitions.get(definition) {
            Some(levels) if !levels.is_empty() => Some(definition),
            _ => self
                .uses
                .get(definition)
                .and_then(|name| self.links.get(name))
                .map(String::as_str),
        }
    }

    /// The level of an instance's definition that a paragraph style is
    /// linked to.
    fn styled_level(&self, num: &str, style: &str) -> Option<usize> {
        self.definitions
            .get(self.definition(num)?)?
            .iter()
            .position(|level| level.style.as_deref() == Some(style))
    }

    /// The label of the next paragraph of instance `num` at `level`, its
    /// counters advanced: `-` for a bullet, or for a list without a
    /// definition.
    fn next(&mut self, num: &str, level: usize) -> String {
        let Some(definition) = self.definition(num).map(str::to_owned) else {
            return "-".to_owned();
        };
        let Some(levels) = self.definitions.get(&definition) else {
            return "-".to_owned();
        };
        let starts = self
            .instances
            .get(num)
            .map(|(_, starts)| starts.clone())
            .unwrap_or_default();
        let start = |index: usize| {
            starts
                .get(&index)
                .copied()
                .or_else(|| levels.get(index).map(|level| level.start))
                .unwrap_or(0)
        };
        let (counters, last) = self
            .counters
            .entry(definition.clone())
            .or_insert_with(|| ([None; 9], String::new()));
        if last != num {
            for index in starts.keys().filter(|index| **index < 9) {
                counters[*index] = None;
            }
            num.clone_into(last);
        }
        counters[level] = Some(match counters[level] {
            Some(value) => value.saturating_add(1),
            None => start(level),
        });
        for deeper in &mut counters[level + 1..] {
            *deeper = None;
        }
        let Some(spec) = levels.get(level) else {
            return "-".to_owned();
        };
        match spec.format.as_str() {
            "bullet" => return "-".to_owned(),
            "none" => return spec.text.trim().to_owned(),
            _ => {}
        }
        let mut label = String::new();
        let mut characters = spec.text.chars().peekable();
        while let Some(character) = characters.next() {
            if character == '%'
                && let Some(index) = characters
                    .peek()
                    .and_then(|digit| digit.to_digit(10))
                    .filter(|digit| (1..=9).contains(digit))
            {
                characters.next();
                let index = index as usize - 1;
                let value = counters[index].unwrap_or_else(|| start(index));
                let format = levels
                    .get(index)
                    .map_or("decimal", |level| level.format.as_str());
                label.push_str(&counter_text(value, format));
            } else {
                label.push(character);
            }
        }
        label.trim().to_owned()
    }
}

/// A list counter as a number format writes it.
fn counter_text(value: u64, format: &str) -> String {
    const CIRCLED: [char; 20] = [
        '①', '②', '③', '④', '⑤', '⑥', '⑦', '⑧', '⑨', '⑩', '⑪', '⑫', '⑬', '⑭', '⑮', '⑯', '⑰', '⑱',
        '⑲', '⑳',
    ];
    const STEMS: [char; 10] = ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸'];
    match format {
        "decimalZero" => format!("{value:02}"),
        "lowerLetter" | "upperLetter" if (1..=LETTER_MAX).contains(&value) => {
            // Word repeats the letter past z: y, z, aa, bb.
            let letter = (b'a' + ((value - 1) % 26) as u8) as char;
            let text = letter.to_string().repeat(((value - 1) / 26 + 1) as usize);
            if format == "upperLetter" {
                text.to_uppercase()
            } else {
                text
            }
        }
        "lowerRoman" | "upperRoman" if (1..4000).contains(&value) => {
            let text = roman(value);
            if format == "lowerRoman" {
                text.to_lowercase()
            } else {
                text
            }
        }
        "chineseCounting"
        | "chineseCountingThousand"
        | "chineseLegalSimplified"
        | "japaneseCounting"
        | "taiwaneseCounting"
        | "ideographDigital"
            if value < 10_000 =>
        {
            chinese(value)
        }
        "ideographTraditional" if (1..=10).contains(&value) => {
            STEMS[value as usize - 1].to_string()
        }
        "decimalEnclosedCircle" | "decimalEnclosedCircleChinese" if (1..=20).contains(&value) => {
            CIRCLED[value as usize - 1].to_string()
        }
        "decimalEnclosedParen" => format!("({value})"),
        "decimalFullWidth" | "decimalFullWidth2" => value
            .to_string()
            .chars()
            .map(|digit| char::from_u32(digit as u32 - '0' as u32 + 0xFF10).unwrap_or(digit))
            .collect(),
        _ => value.to_string(),
    }
}

fn roman(mut value: u64) -> String {
    const NUMERALS: [(u64, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut text = String::new();
    for (size, numeral) in NUMERALS {
        while value >= size {
            text.push_str(numeral);
            value -= size;
        }
    }
    text
}

/// A number below 10 000 in Chinese numerals: 十, 十五, 二十, 一百零一.
fn chinese(value: u64) -> String {
    const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
    if value == 0 {
        return "零".to_owned();
    }
    let mut text = String::new();
    let mut zero = false;
    for (power, unit) in [(1000, "千"), (100, "百"), (10, "十"), (1, "")] {
        let digit = (value / power % 10) as usize;
        if digit == 0 {
            zero = !text.is_empty();
            continue;
        }
        if zero {
            text.push('零');
            zero = false;
        }
        if !(power == 10 && digit == 1 && text.is_empty()) {
            text.push(DIGITS[digit]);
        }
        text.push_str(unit);
    }
    text
}

fn excel(package: &mut Package<Cursor<&[u8]>>) -> Result<OfficeText, String> {
    let workbook = package.main_part("xl/workbook.xml")?;
    let xml = package
        .part(&workbook)?
        .ok_or_else(|| "it has no workbook".to_owned())?;
    let relationships = package.relationships(&workbook)?;
    let mut sheets: Vec<(String, Option<String>, bool)> = Vec::new();
    let mut date1904 = false;
    walk(&xml, |step| {
        if let Step::Open(element) = step {
            match element.local_name().as_ref() {
                "sheet" => sheets.push((
                    attr(element, "name").unwrap_or_default(),
                    relationship_id(element),
                    attr(element, "state").is_some_and(|state| state != "visible"),
                )),
                "workbookPr" => {
                    date1904 = matches!(attr(element, "date1904").as_deref(), Some("1" | "true"));
                }
                _ => {}
            }
        }
    })?;
    let shared = match relationships.target("sharedStrings") {
        Some(part) => shared_strings(package, &part)?,
        None => Vec::new(),
    };
    let clocks = match relationships.target("styles") {
        Some(part) => clock_styles(package, &part)?,
        None => Vec::new(),
    };
    let count = sheets.len();
    let mut lines = Lines::default();
    let mut has_text = false;
    for (index, (name, id, hidden)) in sheets.iter().enumerate() {
        if lines.full() {
            break;
        }
        let hidden = if *hidden { " (hidden)" } else { "" };
        let part = id.as_deref().and_then(|id| relationships.part(id));
        let (rows, sheet_truncated) = match part {
            Some(part) => match package.part(&part)? {
                Some(xml) => sheet_rows(
                    &xml,
                    &shared,
                    &clocks,
                    date1904,
                    lines.remaining_bytes(),
                )?,
                None => (Vec::new(), false),
            },
            None => (Vec::new(), false),
        };
        let first_column = rows
            .iter()
            .flat_map(|(_, cells)| cells.iter().map(|(column, _)| *column))
            .min();
        let Some(first_column) = first_column else {
            if sheet_truncated {
                has_text = true;
                lines.mark_full();
                break;
            }
            lines.push(format!(
                "--- Sheet {} of {count}: {name}{hidden} (empty) ---",
                index + 1
            ));
            continue;
        };
        let last_column = rows
            .iter()
            .flat_map(|(_, cells)| cells.iter().map(|(column, _)| *column))
            .max()
            .unwrap_or(first_column);
        let first_row = rows.first().map_or(1, |(row, _)| *row);
        let last_row = rows.last().map_or(1, |(row, _)| *row);
        lines.push(format!(
            "--- Sheet {} of {count}: {name}{hidden} ({}{first_row}:{}{last_row}; each row is its number, then its cells from column {} separated by tabs) ---",
            index + 1,
            column_name(first_column),
            column_name(last_column),
            column_name(first_column),
        ));
        for (row, cells) in &rows {
            if lines.full() {
                break;
            }
            let width = cells
                .last()
                .map_or(0, |(column, _)| column - first_column + 1);
            let remaining = lines.remaining_bytes();
            let min_row_bytes = width.saturating_sub(1);
            if min_row_bytes > remaining {
                has_text = true;
                lines.mark_full();
                break;
            }
            let mut values = vec![String::new(); width];
            for (column, value) in cells {
                values[column - first_column] = value.replace(['\t', '\n', '\r'], " ");
            }
            lines.push(format!("{row}: {}", values.join("\t")));
            has_text = true;
        }
        if sheet_truncated {
            lines.mark_full();
            break;
        }
    }
    Ok(OfficeText {
        lines: lines.finish(),
        units: count,
        has_text,
    })
}

/// A sheet's non-empty rows by number, each with its cells by column
/// (1-based) as shown.
type Rows = Vec<(u64, Vec<(usize, Arc<str>)>)>;

/// A sheet's non-empty cells by row, each row's cells by column, both in
/// order. Stops collecting once cumulative cell text reaches `remaining_bytes`
/// so repeated references to large shared strings cannot amplify memory.
fn sheet_rows(
    xml: &str,
    shared: &[Arc<str>],
    clocks: &[Clock],
    date1904: bool,
    remaining_bytes: usize,
) -> Result<(Rows, bool), String> {
    #[derive(Default)]
    struct Cell {
        column: usize,
        kind: String,
        style: usize,
        value: String,
        formula: String,
    }
    let mut rows: Rows = Vec::new();
    let mut cell: Option<Cell> = None;
    let (mut value, mut inline, mut text, mut phonetic) = (false, false, false, false);
    let mut formula = false;
    let mut next_row = 1u64;
    let mut cell_bytes: usize = 0;
    let mut truncated = false;
    walk(xml, |step| {
        if truncated {
            return;
        }
        match step {
            Step::Open(element) => match element.local_name().as_ref() {
                "row" => {
                    let row = attr(element, "r")
                        .and_then(|row| row.parse().ok())
                        .unwrap_or(next_row);
                    next_row = row.saturating_add(1);
                    rows.push((row, Vec::new()));
                }
                "c" => {
                    let previous = rows
                        .last()
                        .and_then(|(_, cells)| cells.last())
                        .map_or(0, |(column, _)| *column);
                    cell = Some(Cell {
                        column: attr(element, "r")
                            .and_then(|reference| column_index(&reference))
                            .unwrap_or(previous + 1),
                        kind: attr(element, "t").unwrap_or_else(|| "n".to_owned()),
                        style: attr(element, "s")
                            .and_then(|style| style.parse().ok())
                            .unwrap_or(0),
                        value: String::new(),
                        formula: String::new(),
                    });
                }
                "v" => value = true,
                "f" => formula = true,
                "is" => inline = true,
                "t" => text = true,
                "rPh" => phonetic = true,
                _ => {}
            },
            Step::Text(content) => {
                if let Some(cell) = cell.as_mut() {
                    if value || (inline && text && !phonetic) {
                        cell.value.push_str(content);
                    } else if formula {
                        cell.formula.push_str(content);
                    }
                }
            }
            Step::Close(name) => match name {
                "v" => value = false,
                "f" => formula = false,
                "is" => inline = false,
                "t" => text = false,
                "rPh" => phonetic = false,
                "c" => {
                    let Some(cell) = cell.take() else {
                        return;
                    };
                    let shown: Arc<str> = match cell.kind.as_str() {
                        "s" => cell
                            .value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|index| shared.get(index).cloned())
                            .unwrap_or_else(|| Arc::from("")),
                        "b" => Arc::from(match cell.value.trim() {
                            "1" => "TRUE",
                            "0" => "FALSE",
                            other => other,
                        }),
                        "n" => {
                            let clock = clocks.get(cell.style).copied().unwrap_or_default();
                            Arc::from(number(&cell.value, clock, date1904))
                        }
                        _ => Arc::from(cell.value),
                    };
                    // A formula a program wrote without computing it has no
                    // cached value; the formula is what there is to show.
                    let shown = if shown.trim().is_empty() && !cell.formula.trim().is_empty() {
                        Arc::from(format!("={}", cell.formula.trim()))
                    } else {
                        shown
                    };
                    if !shown.trim().is_empty()
                        && let Some((_, cells)) = rows.last_mut()
                    {
                        let next_bytes = cell_bytes.saturating_add(shown.len()).saturating_add(1);
                        if next_bytes > remaining_bytes {
                            truncated = true;
                            return;
                        }
                        cell_bytes = next_bytes;
                        cells.push((cell.column, shown));
                    }
                }
                _ => {}
            },
        }
    })?;
    rows.retain(|(_, cells)| !cells.is_empty());
    for (_, cells) in &mut rows {
        cells.sort_by_key(|(column, _)| *column);
    }
    rows.sort_by_key(|(row, _)| *row);
    Ok((rows, truncated))
}

fn shared_strings(package: &mut Package<Cursor<&[u8]>>, part: &str) -> Result<Vec<Arc<str>>, String> {
    let mut strings: Vec<String> = Vec::new();
    let Some(xml) = package.part(part)? else {
        return Ok(Vec::new());
    };
    let (mut text, mut phonetic) = (false, false);
    walk(&xml, |step| match step {
        Step::Open(element) => match element.local_name().as_ref() {
            "si" => strings.push(String::new()),
            "t" => text = true,
            "rPh" => phonetic = true,
            _ => {}
        },
        Step::Text(content) => {
            if text
                && !phonetic
                && let Some(string) = strings.last_mut()
            {
                string.push_str(content);
            }
        }
        Step::Close("t") => text = false,
        Step::Close("rPh") => phonetic = false,
        _ => {}
    })?;
    Ok(strings.into_iter().map(Arc::from).collect())
}

/// How a cell style shows a number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Clock {
    #[default]
    Number,
    /// A date, with its time of day when it has one.
    Date,
    /// A time of day.
    Time,
    /// Hours, minutes and seconds in all, as `[h]:mm:ss` shows them.
    Elapsed,
}

/// How each cell style (`s`, an index into `cellXfs`) shows a number.
fn clock_styles(package: &mut Package<Cursor<&[u8]>>, part: &str) -> Result<Vec<Clock>, String> {
    let mut styles = Vec::new();
    let Some(xml) = package.part(part)? else {
        return Ok(styles);
    };
    let mut formats: HashMap<u32, String> = HashMap::new();
    let mut cell_formats: Vec<u32> = Vec::new();
    let mut inside = false;
    walk(&xml, |step| match step {
        Step::Open(element) => match element.local_name().as_ref() {
            "numFmt" => {
                if let (Some(id), Some(code)) = (
                    attr(element, "numFmtId").and_then(|id| id.parse().ok()),
                    attr(element, "formatCode"),
                ) {
                    formats.insert(id, code);
                }
            }
            "cellXfs" => inside = true,
            "xf" if inside => cell_formats.push(
                attr(element, "numFmtId")
                    .and_then(|id| id.parse().ok())
                    .unwrap_or(0),
            ),
            _ => {}
        },
        Step::Close("cellXfs") => inside = false,
        _ => {}
    })?;
    styles.extend(cell_formats.iter().map(|id| match formats.get(id) {
        Some(code) => clock_code(code),
        // The built-in formats: dates, East Asian dates among them, then
        // times of day, then `[h]:mm:ss`.
        None => match id {
            14..=17 | 22 | 27..=31 | 36 | 50..=54 | 57 | 58 => Clock::Date,
            18..=21 | 32..=35 | 45 | 47 | 55 | 56 => Clock::Time,
            46 => Clock::Elapsed,
            _ => Clock::Number,
        },
    }));
    Ok(styles)
}

/// How a number format code shows a number: as a date when it has a year,
/// day or month, a time when it has only hours, minutes or seconds, and
/// elapsed time when it brackets one, as `[h]`. Quoted text, escapes and other
/// bracketed tags (colours, conditions, locales) do not count.
fn clock_code(code: &str) -> Clock {
    let section = code.split(';').next().unwrap_or_default();
    let mut characters = section.chars();
    let (mut quoted, mut day, mut month, mut time) = (false, false, false, false);
    while let Some(character) = characters.next() {
        match character.to_ascii_lowercase() {
            '"' => quoted = !quoted,
            _ if quoted => {}
            // The next character is shown as itself, repeated or as its width.
            '\\' | '_' | '*' => {
                characters.next();
            }
            '[' => {
                let tag: String = characters
                    .by_ref()
                    .take_while(|character| *character != ']')
                    .map(|character| character.to_ascii_lowercase())
                    .collect();
                let mut units = tag.chars();
                if let Some(unit) = units.next()
                    && matches!(unit, 'h' | 'm' | 's')
                    && units.all(|other| other == unit)
                {
                    return Clock::Elapsed;
                }
            }
            'y' | 'd' => day = true,
            'm' => month = true,
            'h' | 's' => time = true,
            _ => {}
        }
    }
    // Beside hours or seconds, `m` is minutes.
    match (day || (month && !time), time || month) {
        (true, _) => Clock::Date,
        (false, true) => Clock::Time,
        (false, false) => Clock::Number,
    }
}

/// A numeric cell as Excel's General format shows it, to 15 significant
/// digits, or as a date or time when its style is one.
fn number(raw: &str, clock: Clock, date1904: bool) -> String {
    let Ok(value) = raw.trim().parse::<f64>() else {
        return raw.to_owned();
    };
    if !value.is_finite() {
        return raw.to_owned();
    }
    if let Some(shown) = excel_clock(value, clock, date1904) {
        return shown;
    }
    format!("{value:.14e}")
        .parse::<f64>()
        .unwrap_or(value)
        .to_string()
}

/// An Excel serial date: days since 1899-12-30, or 1904-01-01 in a 1904
/// workbook, the fraction being the time of day. Serials before 1900-03-01
/// count from a day later: Excel keeps Lotus's 1900-02-29.
fn excel_clock(serial: f64, clock: Clock, date1904: bool) -> Option<String> {
    if clock == Clock::Number || !(0.0..2_958_466.0).contains(&serial) {
        return None;
    }
    let total = (serial * 86_400.0).round() as i64;
    let (days, seconds) = (total / 86_400, total % 86_400);
    let time = |hours: i64| format!("{hours:02}:{:02}:{:02}", seconds / 60 % 60, seconds % 60);
    match clock {
        Clock::Time => return Some(time(seconds / 3600)),
        Clock::Elapsed => {
            return Some(format!(
                "{}:{:02}:{:02}",
                total / 3600,
                total / 60 % 60,
                total % 60
            ));
        }
        _ => {}
    }
    if days == 0 && !date1904 {
        return Some(time(seconds / 3600));
    }
    let (epoch, days) = if date1904 {
        ((1904, 1, 1), days)
    } else if days < 61 {
        ((1899, 12, 31), days)
    } else {
        ((1899, 12, 30), days)
    };
    let date = chrono::NaiveDate::from_ymd_opt(epoch.0, epoch.1, epoch.2)?
        .checked_add_signed(chrono::TimeDelta::try_days(days)?)?;
    use chrono::Datelike;
    let day = format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day());
    Some(if seconds == 0 {
        day
    } else {
        format!("{day} {}", time(seconds / 3600))
    })
}

/// The 1-based column of a cell reference such as `AB12`.
fn column_index(reference: &str) -> Option<usize> {
    let letters: String = reference
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect();
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    Some(letters.chars().fold(0, |index, letter| {
        index * 26 + (letter.to_ascii_uppercase() as usize - 'A' as usize + 1)
    }))
}

fn column_name(mut column: usize) -> String {
    let mut name = Vec::new();
    while column > 0 {
        let remainder = (column - 1) % 26;
        name.push((b'A' + remainder as u8) as char);
        column = (column - 1) / 26;
    }
    name.iter().rev().collect()
}

fn powerpoint(package: &mut Package<Cursor<&[u8]>>) -> Result<OfficeText, String> {
    let presentation = package.main_part("ppt/presentation.xml")?;
    let xml = package
        .part(&presentation)?
        .ok_or_else(|| "it has no presentation".to_owned())?;
    let relationships = package.relationships(&presentation)?;
    let mut slides = Vec::new();
    walk(&xml, |step| {
        if let Step::Open(element) = step
            && element.local_name().as_ref() == "sldId"
            && let Some(id) = relationship_id(element)
            && let Some(target) = relationships.part(&id)
        {
            slides.push(target);
        }
    })?;
    let count = slides.len();
    let mut lines = Lines::default();
    let mut has_text = false;
    for (index, slide) in slides.iter().enumerate() {
        let Some(xml) = package.part(slide)? else {
            continue;
        };
        let own = package.relationships(slide)?;
        let (text, hidden) = slide_text(&xml, false, &own.links)?;
        let notes = match own.target("notesSlide") {
            Some(notes) => match package.part(&notes)? {
                Some(xml) => slide_text(&xml, true, &package.relationships(&notes)?.links)?.0,
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        let hidden = if hidden { " (hidden)" } else { "" };
        lines.push(format!("--- Slide {} of {count}{hidden} ---", index + 1));
        has_text |= !text.is_empty() || !notes.is_empty();
        for line in text {
            lines.push(line);
        }
        if !notes.is_empty() {
            lines.push("Notes:");
            for line in notes {
                lines.push(line);
            }
        }
        lines.push("");
    }
    Ok(OfficeText {
        lines: lines.finish(),
        units: count,
        has_text,
    })
}

/// A slide's lines, its title marked as a heading and each paragraph indented
/// by its level, and whether it is hidden. A slide's number, date and footer
/// are left out; of a notes page only the notes themselves count.
fn slide_text(
    xml: &str,
    notes: bool,
    links: &HashMap<String, String>,
) -> Result<(Vec<String>, bool), String> {
    let mut lines = Lines::default();
    // Each open shape's placeholder type, when it has one.
    let mut shapes: Vec<Option<String>> = Vec::new();
    let mut tables: Vec<Table> = Vec::new();
    let mut paragraph: Option<(String, usize)> = None;
    // The run being read: where its text starts, and the link it is.
    let (mut run, mut link): (Option<usize>, Option<String>) = (None, None);
    let mut skip = Skip::new(&["Fallback"]);
    let (mut text, mut hidden) = (false, false);
    walk(xml, |step| {
        if skip.skips(&step) {
            return;
        }
        match step {
            Step::Open(element) => match element.local_name().as_ref() {
                "sld" => hidden = attr(element, "show").as_deref() == Some("0"),
                "sp" | "graphicFrame" => shapes.push(None),
                "ph" => {
                    if let Some(shape) = shapes.last_mut() {
                        *shape = Some(attr(element, "type").unwrap_or_else(|| "body".to_owned()));
                    }
                }
                "p" => paragraph = Some((String::new(), 0)),
                "r" => {
                    run = paragraph.as_ref().map(|(content, _)| content.len());
                    link = None;
                }
                "hlinkClick" if run.is_some() => {
                    link = relationship_id(element).and_then(|id| links.get(&id).cloned());
                }
                "pPr" => {
                    if let (Some((_, level)), Some(found)) = (
                        paragraph.as_mut(),
                        attr(element, "lvl").and_then(|level| level.parse::<usize>().ok()),
                    ) {
                        *level = found.min(8);
                    }
                }
                "t" => text = true,
                "br" => {
                    if let Some((content, _)) = paragraph.as_mut() {
                        content.push('\n');
                    }
                }
                "tbl" => tables.push(Table::default()),
                "tr" => {
                    if let Some(table) = tables.last_mut() {
                        table.rows.push(Vec::new());
                    }
                }
                "tc" => {
                    if let Some(row) = tables.last_mut().and_then(|table| table.rows.last_mut()) {
                        row.push(String::new());
                    }
                }
                _ => {}
            },
            Step::Text(content) => {
                if text && let Some((paragraph, _)) = paragraph.as_mut() {
                    paragraph.push_str(content);
                }
            }
            Step::Close(name) => match name {
                "t" => text = false,
                "r" => {
                    if let (Some((content, _)), Some(start)) = (paragraph.as_mut(), run.take()) {
                        close_link(content, link.take().map(|address| (address, start)));
                    }
                }
                "sp" | "graphicFrame" => {
                    shapes.pop();
                }
                "p" => {
                    let Some((content, level)) = paragraph.take() else {
                        return;
                    };
                    if let Some(cell) = tables.last_mut().and_then(Table::cell) {
                        if !cell.is_empty() && !content.trim().is_empty() {
                            cell.push(' ');
                        }
                        cell.push_str(content.trim());
                        return;
                    }
                    let placeholder = shapes.iter().rev().flatten().next().map(String::as_str);
                    if (notes && placeholder != Some("body"))
                        || matches!(placeholder, Some("sldNum" | "dt" | "ftr" | "hdr"))
                    {
                        return;
                    }
                    if content.trim().is_empty() {
                        return;
                    }
                    let title = matches!(placeholder, Some("title" | "ctrTitle"));
                    for line in content.split('\n') {
                        if title {
                            lines.push(format!("# {}", line.trim()));
                        } else {
                            lines.push(format!("{}{}", "  ".repeat(level), line.trim_end()));
                        }
                    }
                }
                "tbl" => {
                    if let Some(table) = tables.pop() {
                        match tables.last_mut().and_then(Table::cell) {
                            Some(cell) => cell.push_str(&table.flattened()),
                            None => table_lines(&table.rows, &mut lines),
                        }
                    }
                }
                _ => {}
            },
        }
    })?;
    Ok((lines.finish(), hidden))
}
