//! Block and inline walking for WordprocessingML parts.

use crate::error::ConvertError;
use crate::formats::docx::numbering::{Counters, Numbering};
use crate::formats::docx::styles::{Styles, on_off, rpr_delta};
use crate::model::{
    Block, Cell, GridBuilder, ImageSource, Inline, LinkTarget, Style, TableKind, inlines_are_empty,
};
use crate::package::Package;
use crate::package::relationships::{RelTarget, Relationships, TargetMode, rel_target_bytes};
use crate::package::xml::{Element, Node, ns};
use crate::shared::blockstyle::{BlockStyle, StyledRun};
use crate::shared::delta::rebase_emphasis;
use crate::shared::fields::{FieldFrame, field_result};
use crate::shared::header::resolve_header_rows;
use crate::shared::hidden::HiddenText;
use crate::shared::list::{ListEntry, ListKey, flush_list};
use crate::shared::math::{omath_para_to_tex, omath_to_tex};
use crate::shared::text::clean_text;
use std::cell::RefCell;
use std::collections::HashMap;

/// Namespaces whose markup this frontend understands; `mc:Choice` branches
/// requiring anything else fall back to `mc:Fallback`.
const SUPPORTED_NS: &[&str] = &[
    ns::W,
    ns::A,
    ns::PIC,
    ns::WP,
    ns::MC,
    ns::CHART,
    ns::DGM,
    ns::VML,
    ns::O_VML,
    ns::WPS,
    ns::WPG,
];

use crate::shared::assets::AssetSink;

pub(super) struct Ctx<'a, 'b> {
    pub pkg: &'b RefCell<Package<'a>>,
    pub rels: Relationships,
    pub base_part: String,
    pub styles: &'b Styles<'b>,
    pub numbering: &'b Numbering,
    pub counters: &'b RefCell<Counters>,
    pub assets: &'b RefCell<AssetSink>,
    /// Pictures met so far (`Document::source_images`).
    pub images: &'b std::cell::Cell<u32>,
    /// Hidden text left out so far (`Document::hidden_text_left_out`).
    pub hidden: &'b RefCell<HiddenText>,
    /// Whether the table style of the cell being parsed hides its text
    /// (`w:vanish`), a toggle layer under the paragraph style.
    pub table_vanish: std::cell::Cell<bool>,
}

impl<'a, 'b> Ctx<'a, 'b> {
    /// The same document-wide dependencies scoped to another package part
    /// (notes parts): only the relationships and base path change.
    pub fn for_part(&self, rels: Relationships, base_part: String) -> Ctx<'a, 'b> {
        Ctx {
            pkg: self.pkg,
            rels,
            base_part,
            styles: self.styles,
            numbering: self.numbering,
            counters: self.counters,
            assets: self.assets,
            images: self.images,
            hidden: self.hidden,
            table_vanish: std::cell::Cell::new(false),
        }
    }

    /// Load an internal relationship target's bytes, resolved against this
    /// part. Failures degrade (log + `None`) per the unified policy;
    /// resource-limit errors always propagate.
    fn rel_part(&self, rel_id: &str) -> Result<Option<RelTarget>, ConvertError> {
        rel_target_bytes(self.pkg, &self.rels, &self.base_part, rel_id)
    }

    fn add_asset(
        &self,
        media_type: String,
        part: String,
        bytes: &[u8],
    ) -> Result<crate::model::AssetId, ConvertError> {
        self.assets.borrow_mut().add(media_type, part, bytes)
    }

    /// Pick the branch of an `mc:AlternateContent` to process.
    fn alternate_branch<'e>(&self, alt: &'e Element) -> Option<&'e Element> {
        crate::shared::mc::alternate_branch(alt, SUPPORTED_NS)
    }
}

pub(super) enum ParaKind {
    Heading {
        level: u8,
        /// The visible number of a numbered heading (with its trailing
        /// separator), prepended to the content: headings have no native
        /// numbering in the output.
        label: Option<String>,
        /// The heading style's own emphasis, subtracted from its runs.
        base: Style,
    },
    ListItem {
        ilvl: usize,
        key: ListKey,
        number: u64,
        label: Option<String>,
    },
    /// A paragraph whose style names a block container.
    Styled(BlockStyle),
    Plain,
}

/// Block runs a following paragraph may extend: a list being built, and a
/// styled container. Only one is ever open, so starting either closes the
/// other.
#[derive(Default)]
pub(super) struct Runs {
    list: Vec<ListEntry>,
    styled: StyledRun,
}

impl Runs {
    fn flush(&mut self, blocks: &mut Vec<Block>) {
        self.styled.flush(blocks);
        flush_list(blocks, &mut self.list);
    }
}

/// A paragraph's content in source order: inline runs interleaved with
/// block attachments (text boxes, charts) at their anchor positions.
pub(super) enum Piece {
    Inlines(Vec<Inline>),
    Blocks(Vec<Block>),
}

pub(super) fn parse_blocks(parent: &Element, ctx: &Ctx) -> Result<Vec<Block>, ConvertError> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut runs = Runs::default();
    collect_blocks(parent, ctx, &mut blocks, &mut runs)?;
    runs.flush(&mut blocks);
    Ok(blocks)
}

fn collect_blocks(
    parent: &Element,
    ctx: &Ctx,
    blocks: &mut Vec<Block>,
    runs: &mut Runs,
) -> Result<(), ConvertError> {
    for child in parent.child_elems() {
        if child.is(ns::MC, "AlternateContent") {
            if let Some(branch) = ctx.alternate_branch(child) {
                collect_blocks(branch, ctx, blocks, runs)?;
            }
            continue;
        }
        if child.is(ns::M, "oMathPara") || child.is(ns::M, "oMath") {
            runs.flush(blocks);
            // An equation outside any paragraph: its runs resolve hidden text
            // against the document defaults and the default paragraph style.
            ctx.hidden.borrow_mut().visible();
            let parity = match ctx.styles.default_paragraph {
                Some(id) => ctx.styles.run_toggles(id)?,
                None => Default::default(),
            };
            let base_hidden =
                ctx.styles.doc_defaults_hidden ^ ctx.table_vanish.get() ^ parity.vanish;
            let mut walker = InlineWalker::new(ctx, ctx.styles.doc_defaults, base_hidden);
            let math = walker.visible_math(child)?;
            blocks.extend(omath_para_to_tex(&math).into_iter().map(Block::Math));
            continue;
        }
        if child.ns.as_deref().is_none_or(|n| n != ns::W) {
            continue;
        }
        match child.local.as_str() {
            "p" => {
                let (kind, pieces, hidden_only) = parse_paragraph(child, ctx)?;
                // A list item whose content is all hidden text disappears
                // with its marker, as other empty paragraphs do.
                if hidden_only && matches!(kind, ParaKind::ListItem { .. }) {
                    continue;
                }
                emit_paragraph(kind, pieces, blocks, runs);
            }
            "tbl" => {
                runs.flush(blocks);
                blocks.extend(parse_table(child, ctx)?);
            }
            "sdt" => {
                if let Some(content) = child.find(ns::W, "sdtContent") {
                    collect_blocks(content, ctx, blocks, runs)?;
                }
            }
            "customXml" => collect_blocks(child, ctx, blocks, runs)?,
            _ => {}
        }
    }
    Ok(())
}

fn emit_paragraph(kind: ParaKind, pieces: Vec<Piece>, blocks: &mut Vec<Block>, runs: &mut Runs) {
    match kind {
        ParaKind::ListItem { ilvl, key, number, label } => {
            runs.styled.flush(blocks);
            let item = pieces_into_blocks(pieces);
            runs.list.push(ListEntry { level: ilvl, key, number, label, blocks: item });
        }
        ParaKind::Styled(style) => {
            flush_list(blocks, &mut runs.list);
            for piece in pieces {
                match piece {
                    Piece::Inlines(inlines) => runs.styled.push(style, inlines, blocks),
                    Piece::Blocks(attachments) => {
                        runs.styled.flush(blocks);
                        blocks.extend(attachments);
                    }
                }
            }
        }
        ParaKind::Heading { level, label, base } => {
            runs.flush(blocks);
            let mut label = label;
            let mut emitted_heading = false;
            for piece in pieces {
                match piece {
                    Piece::Inlines(mut content) if !inlines_are_empty(&content) => {
                        rebase_emphasis(&mut content, base);
                        if !emitted_heading {
                            if let Some(label) = label.take() {
                                content
                                    .insert(0, Inline::Text { text: label, style: Style::PLAIN });
                            }
                            blocks.push(Block::Heading { level, anchor: None, content });
                            emitted_heading = true;
                        } else {
                            // Attachments cannot be nested in a heading, so
                            // subsequent text becomes a paragraph.
                            blocks.push(Block::Paragraph(content));
                        }
                    }
                    Piece::Inlines(_) => {}
                    Piece::Blocks(attachments) => blocks.extend(attachments),
                }
            }
        }
        ParaKind::Plain => {
            runs.flush(blocks);
            blocks.extend(pieces_into_blocks(pieces));
        }
    }
}

/// A paragraph's kind and content, and whether hidden text was all it held.
fn parse_paragraph(p: &Element, ctx: &Ctx) -> Result<(ParaKind, Vec<Piece>, bool), ConvertError> {
    let ppr = p.find(ns::W, "pPr");
    // A paragraph that names no style takes the default paragraph style.
    let pstyle_id = ppr
        .and_then(|pr| pr.find(ns::W, "pStyle"))
        .and_then(|e| e.attr(ns::W, "val"))
        .or(ctx.styles.default_paragraph);

    // Direct paragraph properties overlay the style chain: an explicit
    // outlineLvl of 9 ("no outline level") turns a style heading off.
    let direct_outline: Option<Option<u8>> = ppr
        .and_then(|pr| pr.find(ns::W, "outlineLvl"))
        .and_then(|e| e.attr(ns::W, "val"))
        .and_then(|v| v.parse::<u8>().ok())
        .map(|l| if l < 9 { Some(l + 1) } else { None });
    let style_heading = match pstyle_id {
        Some(id) => ctx.styles.heading_level(id)?,
        None => None,
    };
    let heading = direct_outline.or(style_heading).flatten();
    let style_block = match pstyle_id {
        Some(id) => ctx.styles.block_style(id)?,
        None => None,
    };

    // Numbering resolves independently of heading semantics: a numbered
    // heading advances its sequence and keeps its number visible.
    let numbering = resolve_numbering(ppr, pstyle_id, ctx)?;

    // Toggle properties: the paragraph style chain's true-parity flips the
    // docDefaults base. Headings use the same resolution as body text.
    let parity = match pstyle_id {
        Some(id) => ctx.styles.run_toggles(id)?,
        None => Default::default(),
    };
    let paragraph_level = parity.apply_over(ctx.styles.doc_defaults);
    // `w:vanish` is a toggle property too, over the docDefaults base.
    let paragraph_hidden = ctx.styles.doc_defaults_hidden ^ ctx.table_vanish.get() ^ parity.vanish;

    let kind = match heading {
        Some(level) => {
            let label = match &numbering {
                Some((_, key, number, label)) if key.marker.ordered() => {
                    Some(format!("{} ", label.clone().unwrap_or_else(|| key.marker.label(*number))))
                }
                _ => None,
            };
            ParaKind::Heading { level, label, base: paragraph_level }
        }
        None => match numbering {
            Some((ilvl, key, number, label)) => ParaKind::ListItem { ilvl, key, number, label },
            None => match style_block {
                Some(style) => ParaKind::Styled(style),
                None => ParaKind::Plain,
            },
        },
    };

    // Hidden text never runs on across a paragraph boundary.
    ctx.hidden.borrow_mut().visible();
    let mut walker = InlineWalker::new(ctx, paragraph_level, paragraph_hidden);
    walker.walk(p)?;
    let left_out = walker.left_out;
    let pieces = walker.finish();
    let hidden_only = left_out
        && pieces
            .iter()
            .all(|piece| matches!(piece, Piece::Inlines(inlines) if inlines_are_empty(inlines)));
    Ok((kind, pieces, hidden_only))
}

/// Resolve a paragraph's effective numbering per ECMA-376: the direct
/// `numPr` children are tri-state and merge property-by-property with the
/// style-inherited `numPr` (a missing `numId`/`ilvl` inherits; an explicit
/// `numId` of 0 suppresses). Returns the level, list identity, effective
/// number, and composite label, advancing the instance counters.
#[expect(clippy::type_complexity)]
fn resolve_numbering(
    ppr: Option<&Element>,
    pstyle_id: Option<&str>,
    ctx: &Ctx,
) -> Result<Option<(usize, ListKey, u64, Option<String>)>, ConvertError> {
    let direct = ppr.and_then(|pr| pr.find(ns::W, "numPr"));
    let direct_num_id: Option<u64> = direct
        .and_then(|numpr| numpr.find(ns::W, "numId"))
        .and_then(|e| e.attr(ns::W, "val"))
        .and_then(|v| v.parse().ok());
    let direct_ilvl: Option<usize> = direct
        .and_then(|numpr| numpr.find(ns::W, "ilvl"))
        .and_then(|e| e.attr(ns::W, "val"))
        .and_then(|v| v.parse().ok());

    let num_id = match direct_num_id {
        Some(id) => Some(id),
        None => match pstyle_id {
            Some(id) => ctx.styles.style_num_pr(id)?,
            None => None,
        },
    };
    let Some(num_id) = num_id else {
        return Ok(None);
    };
    if num_id == 0 {
        // numId 0 is explicitly suppressed numbering.
        return Ok(None);
    }
    let Some(instance) = ctx.numbering.instance(num_id) else {
        log::debug!("paragraph references undefined numbering instance {num_id}");
        return Ok(None);
    };
    let ilvl = match (direct_ilvl, pstyle_id) {
        (Some(l), _) => l,
        // Style-referenced numbering carries no usable ilvl (§17.3.1.19);
        // the level comes from the abstract levels' pStyle bindings.
        (None, Some(id)) => ctx.styles.style_numbering_level(id, instance)?.unwrap_or(0),
        (None, None) => 0,
    };
    let def = &instance.levels[ilvl.min(crate::formats::docx::numbering::LEVELS - 1)];
    // A numFmt of "none" is explicitly suppressed numbering.
    let Some(marker) = def.marker else {
        return Ok(None);
    };
    let (number, label) = if marker.ordered() {
        ctx.counters.borrow_mut().next(num_id, ilvl, instance)
    } else {
        (0, None)
    };
    Ok(Some((ilvl, ListKey { instance: num_id, marker }, number, label)))
}

struct InlineWalker<'a, 'b, 'e> {
    ctx: &'e Ctx<'a, 'b>,
    base: Style,
    /// Whether the paragraph's style chain hides its runs (`w:vanish`).
    base_hidden: bool,
    /// Whether hidden text was left out here.
    left_out: bool,
    pieces: Vec<Piece>,
    current: Vec<Inline>,
    fields: Vec<FieldFrame>,
}

impl<'a, 'b, 'e> InlineWalker<'a, 'b, 'e> {
    fn new(ctx: &'e Ctx<'a, 'b>, base: Style, base_hidden: bool) -> Self {
        InlineWalker {
            ctx,
            base,
            base_hidden,
            left_out: false,
            pieces: Vec::new(),
            current: Vec::new(),
            fields: Vec::new(),
        }
    }

    fn push(&mut self, inline: Inline) {
        match self.fields.last_mut() {
            Some(f) if f.in_result => f.inlines.push(inline),
            Some(_) => {}
            None => self.current.push(inline),
        }
    }

    /// Attach block content at the current position in run order.
    fn push_blocks(&mut self, blocks: Vec<Block>) {
        if blocks.is_empty() {
            return;
        }
        if !self.current.is_empty() {
            self.pieces.push(Piece::Inlines(std::mem::take(&mut self.current)));
        }
        self.pieces.push(Piece::Blocks(blocks));
    }

    fn walk(&mut self, elem: &Element) -> Result<(), ConvertError> {
        for child in elem.child_elems() {
            if child.is(ns::MC, "AlternateContent") {
                if let Some(branch) = self.ctx.alternate_branch(child) {
                    self.walk(branch)?;
                }
                continue;
            }
            if child.is(ns::M, "oMathPara") {
                // A math paragraph is displayed on its own line.
                let math = self.visible_math(child)?;
                self.push_blocks(omath_para_to_tex(&math).into_iter().map(Block::Math).collect());
                continue;
            }
            if child.is(ns::M, "oMath") {
                let tex = omath_to_tex(&self.visible_math(child)?);
                if !tex.is_empty() {
                    self.push(Inline::Math(tex));
                }
                continue;
            }
            if child.ns.as_deref().is_none_or(|n| n != ns::W) {
                continue;
            }
            match child.local.as_str() {
                "pPr" => {}
                "r" => self.walk_run(child)?,
                "hyperlink" => {
                    let target = self.hyperlink_link_target(child);
                    let mut inner = InlineWalker::new(self.ctx, self.base, self.base_hidden);
                    inner.walk(child)?;
                    let hidden_label = inner.left_out;
                    self.left_out |= hidden_label;
                    let (content, attachments) = split_pieces(inner.finish());
                    match target {
                        // A link whose whole label is hidden text is hidden
                        // too, and one whose whole label was deleted is
                        // deleted: an empty label would render its URL.
                        Some(_) if hidden_label && inlines_are_empty(&content) => {}
                        Some(_)
                            if super::deleted::holds_deletion(child)
                                && inlines_are_empty(&content)
                                && attachments.is_empty() => {}
                        // An empty label still keeps a resolved target: the
                        // renderer shows the URL as the link text.
                        Some(target) => self.push(Inline::Link { content, target }),
                        None => {
                            for inline in content {
                                self.push(inline);
                            }
                        }
                    }
                    self.push_blocks(attachments);
                }
                "fldSimple" => {
                    let instr = child.attr(ns::W, "instr").unwrap_or("").to_string();
                    let mut inner = InlineWalker::new(self.ctx, self.base, self.base_hidden);
                    inner.walk(child)?;
                    self.left_out |= inner.left_out;
                    let (content, attachments) = split_pieces(inner.finish());
                    self.push_field_result(&instr, content);
                    self.push_blocks(attachments);
                }
                "bookmarkStart" => {
                    if let Some(name) = child.attr(ns::W, "name")
                        && name != "_GoBack"
                    {
                        self.push(Inline::Anchor(name.to_string()));
                    }
                }
                "sdt" => {
                    if let Some(content) = child.find(ns::W, "sdtContent") {
                        self.walk(content)?;
                    }
                }
                // `moveTo` is moved-in text — part of the final document;
                // `customXml` wraps ordinary run content.
                "smartTag" | "ins" | "bdo" | "dir" | "moveTo" | "customXml" => self.walk(child)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn hyperlink_link_target(&self, link: &Element) -> Option<LinkTarget> {
        if let Some(id) = link.attr_qualified(ns::R, "id")
            && let Some(rel) = self.ctx.rels.get(id)
        {
            return Some(crate::shared::fields::classify_rel_target(
                rel.mode == TargetMode::External,
                &rel.target,
            ));
        }
        link.attr(ns::W, "anchor").map(|a| LinkTarget::Anchor(a.to_string()))
    }

    fn walk_run(&mut self, run: &Element) -> Result<(), ConvertError> {
        let (style, hidden) = match run.find(ns::W, "rPr") {
            Some(rpr) => {
                // Character-style chain: another toggle layer over the
                // paragraph-level value. Direct formatting is absolute.
                let char_parity = match rpr.find(ns::W, "rStyle").and_then(|e| e.attr(ns::W, "val"))
                {
                    Some(id) => self.ctx.styles.run_toggles(id)?,
                    None => Default::default(),
                };
                let with_char = char_parity.apply_over(self.base);
                let hidden = on_off(rpr, "vanish").unwrap_or(self.base_hidden ^ char_parity.vanish);
                (rpr_delta(rpr).apply(with_char), hidden)
            }
            None => (self.base, self.base_hidden),
        };
        self.walk_run_content(run, style, hidden)
    }

    /// Whether a run with these properties is hidden (`w:vanish`): a toggle
    /// over the paragraph's value through the character style chain, with
    /// direct formatting absolute.
    fn run_hidden(&self, rpr: Option<&Element>) -> Result<bool, ConvertError> {
        let Some(rpr) = rpr else { return Ok(self.base_hidden) };
        let char_parity = match rpr.find(ns::W, "rStyle").and_then(|e| e.attr(ns::W, "val")) {
            Some(id) => self.ctx.styles.run_toggles(id)?,
            None => Default::default(),
        };
        Ok(on_off(rpr, "vanish").unwrap_or(self.base_hidden ^ char_parity.vanish))
    }

    /// An equation without its hidden runs: math runs (`m:r`) take
    /// `w:vanish` from their `w:rPr` like text runs, and are left out and
    /// counted the same way.
    fn visible_math(&mut self, elem: &Element) -> Result<Element, ConvertError> {
        let mut out = Element {
            ns: elem.ns.clone(),
            local: elem.local.clone(),
            attrs: elem.attrs.clone(),
            children: Vec::with_capacity(elem.children.len()),
        };
        for node in &elem.children {
            match node {
                Node::Elem(run) if run.is(ns::M, "r") => {
                    let text: String =
                        run.child_elems().filter(|t| t.is(ns::M, "t")).map(|t| t.text()).collect();
                    if self.run_hidden(run.find(ns::W, "rPr"))? {
                        self.left_out = true;
                        self.ctx.hidden.borrow_mut().left_out(&text);
                    } else {
                        if !text.is_empty() {
                            self.ctx.hidden.borrow_mut().visible();
                        }
                        out.children.push(node.clone());
                    }
                }
                Node::Elem(child) => out.children.push(Node::Elem(self.visible_math(child)?)),
                Node::Text(_) => out.children.push(node.clone()),
            }
        }
        Ok(out)
    }

    /// Run text, or for a hidden run (`w:vanish`) nothing: hidden text is
    /// left out of the model and counted (`Document::hidden_text_left_out`).
    fn push_text(&mut self, text: String, style: Style, hidden: bool) {
        if hidden {
            self.left_out = true;
            self.ctx.hidden.borrow_mut().left_out(&text);
            return;
        }
        self.ctx.hidden.borrow_mut().visible();
        self.push(Inline::Text { text, style });
    }

    /// A hidden run's text and line breaks are left out; its drawings, note
    /// references and field structure are kept.
    fn walk_run_content(
        &mut self,
        run: &Element,
        style: Style,
        hidden: bool,
    ) -> Result<(), ConvertError> {
        for child in run.child_elems() {
            if child.is(ns::MC, "AlternateContent") {
                if let Some(branch) = self.ctx.alternate_branch(child) {
                    self.walk_run_content(branch, style, hidden)?;
                }
                continue;
            }
            let in_w = child.ns.as_deref().is_some_and(|n| n == ns::W);
            if !in_w {
                continue;
            }
            match child.local.as_str() {
                "t" => {
                    // Run edges carry the spacing between words in documents
                    // that never mark xml:space, and XML leaves unmarked
                    // whitespace to the application, so it is kept.
                    let text = clean_text(child.text().as_ref());
                    if !text.is_empty() {
                        self.push_text(text, style, hidden);
                    }
                }
                "sym" => {
                    if let Some(glyph) = super::symbols::glyph(child) {
                        self.push_text(glyph, style, hidden);
                    }
                }
                "tab" | "ptab" => self.push_text(" ".into(), Style::PLAIN, hidden),
                // A non-breaking hyphen is a visible hyphen, the one the
                // binary and RTF readers emit for the same character.
                "noBreakHyphen" => self.push_text("-".into(), style, hidden),
                // Markdown has no pages or columns, but every w:br still
                // separates the runs around it: dropping a page break
                // outright would join the words on either side. One left at
                // the end of a paragraph is trimmed when the block renders.
                "br" | "cr" if !hidden => self.push(Inline::LineBreak),
                "footnoteReference" => {
                    if let Some(id) = child.attr(ns::W, "id") {
                        self.push(Inline::NoteRef(format!("fn{id}")));
                    }
                }
                "endnoteReference" => {
                    if let Some(id) = child.attr(ns::W, "id") {
                        self.push(Inline::NoteRef(format!("en{id}")));
                    }
                }
                "drawing" | "pict" | "object" => self.walk_drawing(child)?,
                "fldChar" => match child.attr(ns::W, "fldCharType") {
                    Some("begin") => self.fields.push(FieldFrame::default()),
                    Some("separate") => {
                        if let Some(f) = self.fields.last_mut() {
                            f.in_result = true;
                        }
                    }
                    Some("end") => {
                        if let Some(FieldFrame { instr, inlines, .. }) = self.fields.pop() {
                            self.push_field_result(&instr, inlines);
                        }
                    }
                    _ => {}
                },
                "instrText" => {
                    if let Some(f) = self.fields.last_mut() {
                        f.instr.push_str(&child.text());
                    }
                }
                // A phonetic guide (`w:ruby`, run content) keeps its base
                // text where it sits; the guide text (`w:rt`) is annotation
                // and is left out, as XLSX leaves out `rPh`. The base holds
                // runs and the run-level wrappers (`w:ins`, `w:del`, ...),
                // so it is walked as paragraph content, its runs' properties
                // applying over the enclosing run's: a hidden ruby run
                // hides a base that does not show itself again.
                "ruby" => {
                    if let Some(base) = child.find(ns::W, "rubyBase") {
                        let outer = (self.base, self.base_hidden);
                        (self.base, self.base_hidden) = (style, hidden);
                        let walked = self.walk(base);
                        (self.base, self.base_hidden) = outer;
                        walked?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Drawings, VML picts, and embedded objects: text boxes become block
    /// attachments at this position; images/charts/diagrams/objects resolve
    /// through relationships.
    fn walk_drawing(&mut self, elem: &Element) -> Result<(), ConvertError> {
        // Pictures are counted before anything below renders, flattens or
        // drops them (`Document::source_images`).
        let pictures = self.pictures_in(elem);
        self.pictures_met(pictures);

        // Text boxes first: their content is the drawing's content.
        let mut boxes = Vec::new();
        collect_text_boxes(elem, &mut boxes);
        if !boxes.is_empty() {
            let mut blocks = Vec::new();
            for tb in boxes {
                blocks.extend(parse_blocks(tb, self.ctx)?);
            }
            self.push_blocks(blocks);
            return Ok(());
        }

        let descr = elem
            .first_descendant(ns::WP, "docPr")
            .and_then(|d| d.attr(ns::WP, "descr"))
            .map(clean_text)
            .unwrap_or_default();

        // Charts and SmartArt render their textual content.
        if let Some(chart_ref) = elem.first_descendant(ns::CHART, "chart")
            && let Some(rel_id) = chart_ref.attr_qualified(ns::R, "id")
        {
            self.push_blocks(self.chart_blocks(rel_id)?);
            return Ok(());
        }
        if let Some(rel_ids) = elem.first_descendant(ns::DGM, "relIds")
            && let Some(rel_id) = rel_ids.attr_qualified(ns::R, "dm")
        {
            self.push_blocks(self.diagram_blocks(rel_id)?);
            return Ok(());
        }

        // Retain the OLE payload for extraction, but render its VML preview
        // in place when the package contains one. Of an `mc:AlternateContent`
        // only the branch processed is searched, as `pictures_in` counts it.
        if let Some(ole) = self.applicable(elem, ns::O_VML, "OLEObject").into_iter().next() {
            let prog_id = ole.attr(ns::O_VML, "ProgID").unwrap_or("object").to_string();
            let alt = if descr.trim().is_empty() {
                format!("Embedded object: {prog_id}")
            } else {
                descr.clone()
            };
            let payload = match ole.attr_qualified(ns::R, "id") {
                Some(rel_id) => match self.ctx.rel_part(rel_id)? {
                    Some((part, bytes)) => Some(ImageSource::Asset(self.ctx.add_asset(
                        "application/vnd.ms-ole-object".into(),
                        part,
                        &bytes,
                    )?)),
                    None => None,
                },
                None => None,
            };
            let shape_id = ole.attr(ns::O_VML, "ShapeID");
            let preview_rel = self
                .applicable(elem, ns::VML, "shape")
                .into_iter()
                .filter(|shape| shape_id.is_none_or(|id| shape.attr(ns::VML, "id") == Some(id)))
                .find_map(|shape| self.applicable(shape, ns::VML, "imagedata").into_iter().next())
                .and_then(|image| image.attr_qualified(ns::R, "id"));
            let preview = match preview_rel {
                Some(rel_id) => crate::shared::assets::rel_image_source(
                    self.ctx.pkg,
                    &self.ctx.rels,
                    &self.ctx.base_part,
                    self.ctx.assets,
                    rel_id,
                )?,
                None => None,
            };
            let source = preview
                .filter(|source| matches!(source, ImageSource::Asset(_)))
                .or(payload)
                .unwrap_or(ImageSource::Unavailable);
            self.push(Inline::Image { alt, source });
            return Ok(());
        }

        // Bitmap images: DrawingML blip or VML imagedata, of the branch
        // processed, as above.
        let image_rel = self
            .applicable(elem, ns::A, "blip")
            .into_iter()
            .next()
            .and_then(|b| {
                b.attr_qualified(ns::R, "embed").or_else(|| b.attr_qualified(ns::R, "link"))
            })
            .or_else(|| {
                self.applicable(elem, ns::VML, "imagedata")
                    .into_iter()
                    .next()
                    .and_then(|i| i.attr_qualified(ns::R, "id"))
            });
        if let Some(rel_id) = image_rel {
            // External-mode targets (`r:link`) become external image
            // sources; embedded targets are retained as assets.
            let source = crate::shared::assets::rel_image_source(
                self.ctx.pkg,
                &self.ctx.rels,
                &self.ctx.base_part,
                self.ctx.assets,
                rel_id,
            )?;
            match source {
                Some(source) => self.push(Inline::Image { alt: descr, source }),
                None => {
                    if !descr.trim().is_empty() {
                        self.push(Inline::Image { alt: descr, source: ImageSource::Unavailable });
                    }
                }
            }
            return Ok(());
        }

        if !descr.trim().is_empty() {
            // A described drawing with no picture element (a shape): its
            // alt text stands for it.
            if pictures == 0 {
                self.pictures_met(1);
            }
            self.push(Inline::Image { alt: descr, source: ImageSource::Unavailable });
        }
        Ok(())
    }

    /// The descendants of `elem` named `ns:local`, in document order,
    /// searching only the processed branch of each `mc:AlternateContent`.
    fn applicable<'x>(&self, elem: &'x Element, ns: &str, local: &str) -> Vec<&'x Element> {
        fn collect<'e>(
            walker: &InlineWalker<'_, '_, '_>,
            elem: &'e Element,
            ns: &str,
            local: &str,
            found: &mut Vec<&'e Element>,
        ) {
            for child in elem.child_elems() {
                if child.is(ns::MC, "AlternateContent") {
                    if let Some(branch) = walker.ctx.alternate_branch(child) {
                        collect(walker, branch, ns, local, found);
                    }
                    continue;
                }
                if child.is(ns, local) {
                    found.push(child);
                }
                collect(walker, child, ns, local, found);
            }
        }
        let mut found = Vec::new();
        collect(self, elem, ns, local, &mut found);
        found
    }

    fn pictures_met(&self, pictures: u32) {
        self.ctx.images.set(self.ctx.images.get().saturating_add(pictures));
    }

    /// The pictures in a drawing, VML pict or embedded object whose content
    /// is not text: each DrawingML `a:blip` and VML `v:imagedata`, embedded
    /// or with its part missing, and each `o:OLEObject`, whose VML preview
    /// is the same object and does not count again. A linked picture
    /// renders as `![alt](url)` and is not counted. Text-box content is
    /// walked as blocks of its own, and of an `mc:AlternateContent` only
    /// the branch processed counts.
    fn pictures_in(&self, elem: &Element) -> u32 {
        #[derive(Default)]
        struct Found {
            objects: u32,
            blips: u32,
            image_data: u32,
        }
        fn collect(walker: &InlineWalker<'_, '_, '_>, elem: &Element, found: &mut Found) {
            for child in elem.child_elems() {
                if child.is(ns::W, "txbxContent") {
                    continue;
                }
                if child.is(ns::MC, "AlternateContent") {
                    if let Some(branch) = walker.ctx.alternate_branch(child) {
                        collect(walker, branch, found);
                    }
                    continue;
                }
                if child.is(ns::O_VML, "OLEObject") {
                    found.objects += 1;
                } else if child.is(ns::A, "blip") {
                    if !walker.linked(
                        child.attr_qualified(ns::R, "embed"),
                        child.attr_qualified(ns::R, "link"),
                    ) {
                        found.blips += 1;
                    }
                } else if child.is(ns::VML, "imagedata")
                    && !walker.linked(None, child.attr_qualified(ns::R, "id"))
                {
                    found.image_data += 1;
                }
                collect(walker, child, found);
            }
        }
        let mut found = Found::default();
        collect(self, elem, &mut found);
        if found.objects > 0 { found.objects + found.blips } else { found.blips + found.image_data }
    }

    /// Whether a picture with these relationship ids renders as a linked
    /// image: no embedded part, and an external target to point at.
    fn linked(&self, embed: Option<&str>, link: Option<&str>) -> bool {
        embed.is_none()
            && link
                .and_then(|id| self.ctx.rels.get(id))
                .is_some_and(|rel| rel.mode == TargetMode::External && !rel.target.is_empty())
    }

    /// Textual extraction of a chart part via `shared::drawingml`.
    fn chart_blocks(&self, rel_id: &str) -> Result<Vec<Block>, ConvertError> {
        let Some((part, bytes)) = self.ctx.rel_part(rel_id)? else {
            return Ok(Vec::new());
        };
        match crate::package::xml::parse_xml(&bytes) {
            Ok(root) => crate::shared::drawingml::chart_blocks(
                &root,
                &mut self.ctx.pkg.borrow_mut().chart_grid_slots,
            ),
            Err(e) if e.is_fatal() => Err(e),
            Err(e) => {
                log::warn!("skipping corrupt chart part {part}: {e}");
                Ok(Vec::new())
            }
        }
    }

    /// Textual extraction of a SmartArt data part via `shared::drawingml`.
    fn diagram_blocks(&self, rel_id: &str) -> Result<Vec<Block>, ConvertError> {
        let Some((part, bytes)) = self.ctx.rel_part(rel_id)? else {
            return Ok(Vec::new());
        };
        match crate::package::xml::parse_xml(&bytes) {
            Ok(root) => Ok(crate::shared::drawingml::diagram_blocks(&root)),
            Err(e) if e.is_fatal() => Err(e),
            Err(e) => {
                log::warn!("skipping corrupt diagram part {part}: {e}");
                Ok(Vec::new())
            }
        }
    }

    fn push_field_result(&mut self, instr: &str, content: Vec<Inline>) {
        for inline in field_result(instr, content) {
            self.push(inline);
        }
    }

    fn finish(mut self) -> Vec<Piece> {
        while let Some(frame) = self.fields.pop() {
            for inline in frame.inlines {
                self.push(inline);
            }
        }
        if !self.current.is_empty() {
            self.pieces.push(Piece::Inlines(self.current));
        }
        self.pieces
    }
}

fn split_pieces(pieces: Vec<Piece>) -> (Vec<Inline>, Vec<Block>) {
    let mut inlines = Vec::new();
    let mut blocks = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Inlines(mut i) => inlines.append(&mut i),
            Piece::Blocks(b) => blocks.extend(b),
        }
    }
    (inlines, blocks)
}

fn pieces_into_blocks(pieces: Vec<Piece>) -> Vec<Block> {
    let mut blocks = Vec::new();
    for piece in pieces {
        match piece {
            // Visually empty inlines still become a paragraph: a
            // bookmark-only one carries the anchor link resolution binds to.
            Piece::Inlines(inlines) => blocks.push(Block::Paragraph(inlines)),
            Piece::Blocks(attachments) => blocks.extend(attachments),
        }
    }
    blocks
}

/// Find text-box content (`w:txbxContent`) in a drawing or VML pict, skipping
/// `mc:Fallback` so AlternateContent shapes aren't collected twice.
fn collect_text_boxes<'e>(elem: &'e Element, out: &mut Vec<&'e Element>) {
    for child in elem.child_elems() {
        if child.is(ns::MC, "Fallback") {
            continue;
        }
        if child.is(ns::W, "txbxContent") {
            out.push(child);
        } else {
            collect_text_boxes(child, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Tables

struct TcInfo<'e> {
    elem: Option<&'e Element>,
    /// Legacy `hMerge` continuation cells folded into this origin.
    merged: Vec<&'e Element>,
    col_span: usize,
    row_span: usize,
    /// vMerge continuation: this position belongs to the origin above.
    covered: bool,
    /// The origin (row and cell in the matrix) that covers it.
    origin: Option<(usize, usize)>,
}

impl TcInfo<'_> {
    /// Empty single-column filler for `gridBefore`/`gridAfter` positions.
    fn filler() -> Self {
        TcInfo {
            elem: None,
            merged: Vec::new(),
            col_span: 1,
            row_span: 1,
            covered: false,
            origin: None,
        }
    }
}

/// A `w:trPr` grid filler count (`gridBefore`/`gridAfter`).
fn grid_filler(trpr: Option<&Element>, name: &str) -> usize {
    trpr.and_then(|p| p.find(ns::W, name))
        .and_then(|e| e.attr(ns::W, "val"))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .min(1000)
}

/// A table's raw cells with their merges resolved. gridBefore/gridAfter
/// filler materializes as empty cells so every cell keeps its grid column.
fn cell_matrix(tbl: &Element) -> Vec<Vec<TcInfo<'_>>> {
    let mut matrix: Vec<Vec<TcInfo>> = Vec::new();
    for tr in tbl.find_all(ns::W, "tr") {
        let trpr = tr.find(ns::W, "trPr");
        let mut row = Vec::new();
        row.extend((0..grid_filler(trpr, "gridBefore")).map(|_| TcInfo::filler()));
        collect_row_cells(tr, &mut row);
        row.extend((0..grid_filler(trpr, "gridAfter")).map(|_| TcInfo::filler()));
        matrix.push(row);
    }
    // Active vertical-merge chains by grid column.
    let mut active: HashMap<usize, (usize, usize)> = HashMap::new();
    for r in 0..matrix.len() {
        let mut col = 0usize;
        let mut next_active: Vec<(usize, (usize, usize))> = Vec::new();
        for i in 0..matrix[r].len() {
            let (covered, span) = (matrix[r][i].covered, matrix[r][i].col_span);
            if covered {
                if let Some(&(orow, oidx)) = active.get(&col) {
                    matrix[r][i].origin = Some((orow, oidx));
                    matrix[orow][oidx].row_span += 1;
                    for c in col..col + span {
                        next_active.push((c, (orow, oidx)));
                    }
                } else {
                    matrix[r][i].covered = false; // stray continuation
                }
            } else {
                for c in col..col + span {
                    next_active.push((c, (r, i)));
                }
            }
            col += span;
        }
        active = next_active.into_iter().collect();
    }
    matrix
}

/// Whether a cell is marked deleted as a tracked change (`w:cellDel`).
pub(super) fn cell_del(tc: &Element) -> bool {
    tc.find(ns::W, "tcPr").is_some_and(|p| p.find(ns::W, "cellDel").is_some())
}

/// A table's deleted cells: each `w:cellDel` cell, and each continuation
/// merged into one, which shows as part of it.
pub(super) fn deleted_cells(tbl: &Element) -> Vec<&Element> {
    let matrix = cell_matrix(tbl);
    let mut out = Vec::new();
    let origin_deleted = |tc: &TcInfo| tc.elem.is_some_and(cell_del);
    for tc in matrix.iter().flatten() {
        let deleted = origin_deleted(tc)
            || tc.origin.is_some_and(|(row, cell)| origin_deleted(&matrix[row][cell]));
        let merged = tc.merged.iter().filter(|merged| deleted || cell_del(merged));
        out.extend(tc.elem.filter(|_| deleted).into_iter().chain(merged.copied()));
    }
    out
}

pub(super) fn parse_table(tbl: &Element, ctx: &Ctx) -> Result<Vec<Block>, ConvertError> {
    let matrix = cell_matrix(tbl);
    let rows_len = matrix.len();

    // tblHeader is ST_OnOff: an explicit false value is not a header row.
    let header_rows = tbl
        .find_all(ns::W, "tr")
        .take_while(|tr| tr.find(ns::W, "trPr").and_then(|p| on_off(p, "tblHeader")) == Some(true))
        .count();

    let style = TableStyle::of(tbl);
    let width = matrix.iter().map(|row| row.iter().map(|tc| tc.col_span).sum::<usize>()).max();
    let mut builder = GridBuilder::new();
    for (r, row) in matrix.iter().enumerate() {
        builder.next_row();
        let mut col = 0;
        for tc in row {
            let first_col = col;
            col += tc.col_span;
            if tc.covered {
                for _ in 0..tc.col_span {
                    builder.covered();
                }
            } else {
                let vanish = match style.id {
                    Some(id) => {
                        let last_row = r + 1 == rows_len;
                        let last_col = Some(col) == width;
                        ctx.styles.table_vanish(
                            id,
                            &style.conditions(r == 0, last_row, first_col == 0, last_col),
                        )?
                    }
                    None => false,
                };
                let outer = ctx.table_vanish.replace(vanish);
                let parsed = (|| {
                    let mut blocks = match tc.elem {
                        Some(elem) => parse_blocks(elem, ctx)?,
                        None => Vec::new(),
                    };
                    for merged in &tc.merged {
                        blocks.extend(parse_blocks(merged, ctx)?);
                    }
                    Ok::<_, ConvertError>(blocks)
                })();
                ctx.table_vanish.set(outer);
                let blocks = parsed?;
                builder.place(Cell::spanning(blocks, tc.col_span as u32, tc.row_span as u32))?;
            }
        }
    }
    let mut table = builder.finish(TableKind::Data);
    if table.grid.is_empty() {
        return Ok(Vec::new());
    }
    table.header_rows = resolve_header_rows(&table, header_rows);
    Ok(vec![Block::Table(table)])
}

/// A table's style (`w:tblStyle`) and which of its conditional parts its
/// `w:tblLook` turns on.
struct TableStyle<'e> {
    id: Option<&'e str>,
    first_row: bool,
    last_row: bool,
    first_col: bool,
    last_col: bool,
}

impl<'e> TableStyle<'e> {
    fn of(tbl: &'e Element) -> Self {
        let tblpr = tbl.find(ns::W, "tblPr");
        let id = tblpr.and_then(|p| p.find(ns::W, "tblStyle")).and_then(|e| e.attr(ns::W, "val"));
        let look = tblpr.and_then(|p| p.find(ns::W, "tblLook"));
        // Each flag is an ST_OnOff attribute, or a bit of the older hex `w:val`
        // form; an absent flag is off.
        let mask = look
            .and_then(|l| l.attr(ns::W, "val"))
            .and_then(|v| u16::from_str_radix(v, 16).ok())
            .unwrap_or(0);
        let flag = |name: &str, bit: u16| match look.and_then(|l| l.attr(ns::W, name)) {
            Some(value) => matches!(value, "1" | "true" | "on"),
            None => mask & bit != 0,
        };
        TableStyle {
            id,
            first_row: flag("firstRow", 0x0020),
            last_row: flag("lastRow", 0x0040),
            first_col: flag("firstColumn", 0x0080),
            last_col: flag("lastColumn", 0x0100),
        }
    }

    /// The conditional parts that apply to a cell at the given edges.
    /// Banded rows and columns and the corner cells are not resolved.
    fn conditions(
        &self,
        first_row: bool,
        last_row: bool,
        first_col: bool,
        last_col: bool,
    ) -> Vec<&'static str> {
        let mut conditions = vec!["wholeTable"];
        for (on, at, name) in [
            (self.first_row, first_row, "firstRow"),
            (self.last_row, last_row, "lastRow"),
            (self.first_col, first_col, "firstCol"),
            (self.last_col, last_col, "lastCol"),
        ] {
            if on && at {
                conditions.push(name);
            }
        }
        conditions
    }
}

fn collect_row_cells<'e>(parent: &'e Element, cells: &mut Vec<TcInfo<'e>>) {
    for child in parent.child_elems() {
        if child.ns.as_deref().is_none_or(|n| n != ns::W) {
            continue;
        }
        match child.local.as_str() {
            "tc" => {
                let tcpr = child.find(ns::W, "tcPr");
                let covered = tcpr
                    .and_then(|p| p.find(ns::W, "vMerge"))
                    .is_some_and(|v| !matches!(v.attr(ns::W, "val"), Some("restart")));
                let col_span: usize = tcpr
                    .and_then(|p| p.find(ns::W, "gridSpan"))
                    .and_then(|e| e.attr(ns::W, "val"))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1)
                    .clamp(1, 1000);
                // Legacy hMerge: a non-restart hMerge cell folds into the
                // preceding origin, widening its span.
                let hmerge_cont = tcpr
                    .and_then(|p| p.find(ns::W, "hMerge"))
                    .is_some_and(|h| !matches!(h.attr(ns::W, "val"), Some("restart")));
                if hmerge_cont
                    && let Some(prev) = cells.last_mut()
                    && !prev.covered
                {
                    prev.col_span += col_span;
                    prev.merged.push(child);
                    continue;
                }
                cells.push(TcInfo {
                    elem: Some(child),
                    merged: Vec::new(),
                    col_span,
                    row_span: 1,
                    covered,
                    origin: None,
                });
            }
            "sdt" => {
                if let Some(content) = child.find(ns::W, "sdtContent") {
                    collect_row_cells(content, cells);
                }
            }
            "customXml" => collect_row_cells(child, cells),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MarkerKind;

    fn text(value: &str) -> Piece {
        Piece::Inlines(vec![Inline::plain(value)])
    }

    fn assert_text(block: &Block, expected: &str) {
        let Block::Paragraph(inlines) = block else { panic!("expected paragraph: {block:?}") };
        assert_eq!(crate::model::inlines_to_plain_text(inlines), expected);
    }

    #[test]
    fn heading_attachments_keep_source_order() {
        let mut blocks = Vec::new();
        emit_paragraph(
            ParaKind::Heading { level: 2, label: None, base: Style::PLAIN },
            vec![text("before"), Piece::Blocks(vec![Block::Rule]), text("after")],
            &mut blocks,
            &mut Runs::default(),
        );
        let [Block::Heading { content, .. }, Block::Rule, after] = &blocks[..] else {
            panic!("unexpected blocks: {blocks:?}")
        };
        assert_eq!(crate::model::inlines_to_plain_text(content), "before");
        assert_text(after, "after");
    }

    #[test]
    fn list_attachments_keep_source_order_inside_the_item() {
        let mut blocks = Vec::new();
        let mut runs = Runs::default();
        emit_paragraph(
            ParaKind::ListItem {
                ilvl: 0,
                key: ListKey { instance: 1, marker: MarkerKind::Bullet },
                number: 0,
                label: None,
            },
            vec![text("before"), Piece::Blocks(vec![Block::Rule]), text("after")],
            &mut blocks,
            &mut runs,
        );
        runs.flush(&mut blocks);
        let [Block::List(list)] = &blocks[..] else { panic!("unexpected blocks: {blocks:?}") };
        let [before, Block::Rule, after] = &list.items[0].blocks[..] else {
            panic!("unexpected item: {:?}", list.items[0].blocks)
        };
        assert_text(before, "before");
        assert_text(after, "after");
    }

    #[test]
    fn a_bookmark_only_paragraph_keeps_its_anchor() {
        // `inlines_are_empty` is true of a lone anchor, but dropping the
        // paragraph would strip the target a link resolves against.
        let mut blocks = Vec::new();
        emit_paragraph(
            ParaKind::Plain,
            vec![Piece::Inlines(vec![Inline::Anchor("mark".into())])],
            &mut blocks,
            &mut Runs::default(),
        );
        let [Block::Paragraph(inlines)] = &blocks[..] else { panic!("{blocks:?}") };
        assert!(matches!(inlines[..], [Inline::Anchor(_)]), "{inlines:?}");
    }

    #[test]
    fn an_empty_list_item_carries_no_blocks() {
        let mut blocks = Vec::new();
        let mut runs = Runs::default();
        emit_paragraph(
            ParaKind::ListItem {
                ilvl: 0,
                key: ListKey { instance: 1, marker: MarkerKind::Bullet },
                number: 0,
                label: None,
            },
            Vec::new(),
            &mut blocks,
            &mut runs,
        );
        runs.flush(&mut blocks);
        let [Block::List(list)] = &blocks[..] else { panic!("{blocks:?}") };
        assert!(list.items[0].blocks.is_empty(), "{:?}", list.items[0].blocks);
    }

    #[test]
    fn attachments_split_styled_runs_in_place() {
        let mut blocks = Vec::new();
        let mut runs = Runs::default();
        emit_paragraph(
            ParaKind::Styled(BlockStyle::Code),
            vec![text("before"), Piece::Blocks(vec![Block::Rule]), text("after")],
            &mut blocks,
            &mut runs,
        );
        runs.flush(&mut blocks);
        let [
            Block::CodeBlock { text: before, .. },
            Block::Rule,
            Block::CodeBlock { text: after, .. },
        ] = &blocks[..]
        else {
            panic!("unexpected blocks: {blocks:?}")
        };
        assert_eq!(before, "before");
        assert_eq!(after, "after");
    }
}
