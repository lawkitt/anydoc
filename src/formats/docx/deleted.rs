//! Content a tracked change deletes: `w:del`, the old place of a move
//! (`w:moveFrom`) and deleted table cells (`w:cellDel`, with the
//! continuations merged into one).
//!
//! It is decided once, before anything reads a part: each deleted subtree is
//! emptied in place, so content, comment anchors and note references all
//! read only what is left, and the structure around it (grid positions,
//! merges) stays (lawkitt/mdoc#395, lawkitt/mdoc#1330).
//!
//! `w:trPr/w:del` deletes a row and says nothing about its cells' content,
//! which is marked on its own (ECMA-376 Part 1, 17.13.5.12).

use super::content;
use crate::package::xml::{Element, Node, ns};
use std::collections::{HashMap, HashSet};

/// The note references of the parts read so far, by whether the content that
/// holds them was deleted.
#[derive(Default)]
pub(super) struct Deletions {
    body: Refs,
    /// What each note's own body references.
    notes: HashMap<String, Refs>,
}

#[derive(Default)]
struct Refs {
    live: Vec<String>,
    deleted: Vec<String>,
}

impl Deletions {
    /// Empty the deleted content of the document.
    pub(super) fn leave_out_of_document(&mut self, root: &mut Element) {
        self.body = leave_out(root);
    }

    /// Empty the deleted content of the note `id`. The first note of a
    /// duplicated id is the one that renders.
    pub(super) fn leave_out_of_note(&mut self, id: String, note: &mut Element) {
        let refs = leave_out(note);
        self.notes.entry(id).or_insert(refs);
    }

    /// The notes only deleted content references, directly or through
    /// another such note. The renderer also prints notes nothing references,
    /// so they must be left out with that content.
    pub(super) fn notes(&self) -> HashSet<String> {
        let all = || std::iter::once(&self.body).chain(self.notes.values());
        let referenced: HashSet<&String> =
            all().flat_map(|refs| refs.live.iter().chain(&refs.deleted)).collect();
        // A note nothing references prints, so what it references is live.
        let live = self.reach(
            (self.body.live.iter())
                .chain(self.notes.keys().filter(|id| !referenced.contains(id)))
                .cloned(),
        );
        let mut deleted = self.reach(all().flat_map(|refs| &refs.deleted).cloned());
        deleted.retain(|id| !live.contains(id));
        deleted
    }

    /// `from` and every note their bodies reference in turn.
    fn reach(&self, from: impl Iterator<Item = String>) -> HashSet<String> {
        let mut open: Vec<String> = from.collect();
        let mut reached = HashSet::new();
        while let Some(id) = open.pop() {
            if reached.contains(&id) {
                continue;
            }
            if let Some(refs) = self.notes.get(&id) {
                open.extend(refs.live.iter().cloned());
            }
            reached.insert(id);
        }
        reached
    }
}

/// Empty the deleted content in `root`, and say what it referenced and what
/// is left references.
fn leave_out(root: &mut Element) -> Refs {
    let mut cells = HashSet::new();
    // Only a document with a deleted cell pays for resolving merges.
    if root.first_descendant(ns::W, "cellDel").is_some() {
        for tbl in root.descendants(ns::W, "tbl") {
            cells.extend(content::deleted_cells(tbl).into_iter().map(std::ptr::from_ref));
        }
    }
    let mut deleted = Vec::new();
    empty_deleted(root, &cells, &mut deleted);
    Refs { live: note_refs(root), deleted }
}

/// Whether `elem` holds content a tracked change deleted (emptied already).
pub(super) fn holds_deletion(elem: &Element) -> bool {
    elem.descendant_elems().any(deletes_content)
}

fn deletes_content(elem: &Element) -> bool {
    elem.is(ns::W, "del") || elem.is(ns::W, "moveFrom")
}

/// Empty every deleted subtree under `elem`, adding the notes it referenced
/// to `refs`.
fn empty_deleted(elem: &mut Element, cells: &HashSet<*const Element>, refs: &mut Vec<String>) {
    for child in elem.children.iter_mut().filter_map(Node::as_elem_mut) {
        if deletes_content(child) {
            refs.extend(note_refs(child));
            child.children.clear();
        } else if child.is(ns::W, "tc")
            && (cells.contains(&std::ptr::from_ref(child)) || content::cell_del(child))
        {
            refs.extend(note_refs(child));
            empty_cell(child);
        } else {
            empty_deleted(child, cells, refs);
        }
    }
}

/// Keep only a deleted cell's properties, which place it in the grid, and
/// the ends of comment ranges that start or end in it.
fn empty_cell(tc: &mut Element) {
    let mut kept = Vec::new();
    for node in std::mem::take(&mut tc.children) {
        let Node::Elem(child) = node else { continue };
        if child.is(ns::W, "tcPr") {
            kept.push(Node::Elem(child));
            continue;
        }
        let range_end =
            |e: &&Element| e.is(ns::W, "commentRangeStart") || e.is(ns::W, "commentRangeEnd");
        kept.extend(range_end(&&child).then(|| Node::Elem(child.clone())));
        kept.extend(child.descendant_elems().filter(range_end).cloned().map(Node::Elem));
    }
    tc.children = kept;
}

/// The notes referenced under `elem`, as the model names them.
fn note_refs(elem: &Element) -> Vec<String> {
    elem.descendant_elems()
        .filter_map(|e| {
            let prefix = match e.local.as_str() {
                "footnoteReference" if e.is(ns::W, "footnoteReference") => "fn",
                "endnoteReference" if e.is(ns::W, "endnoteReference") => "en",
                _ => return None,
            };
            Some(format!("{prefix}{}", e.attr(ns::W, "id")?))
        })
        .collect()
}
