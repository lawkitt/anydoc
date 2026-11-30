//! RTF table assembly: cell properties captured at `\cellx` time, per-depth
//! row accumulation (nested tables live at `\itap` depth); the canonical
//! grid construction is the shared edge-based assembly (`shared::grid`).

use crate::error::ConvertError;
use crate::model::{Block, Inline, inlines_are_empty};
use crate::shared::blockstyle::{BlockStyle, StyledRun};
use crate::shared::grid::{GridRow, build_edge_table};

pub use crate::shared::grid::CellProp;

#[derive(Default)]
struct CellBuild {
    blocks: Vec<Block>,
    prop: CellProp,
    /// The notes referenced from the cell, nested tables included.
    notes: Vec<String>,
}

#[derive(Default)]
struct RowBuild {
    cells: Vec<CellBuild>,
    header: bool,
}

#[derive(Default)]
struct TableBuild {
    rows: Vec<RowBuild>,
    /// Props declared by the current `\trowd ... \cellx` run.
    row_props: Vec<CellProp>,
    prop_cursor: usize,
    pending_prop: CellProp,
    /// How many cells the row had, the last perhaps not closed yet, when
    /// `row_props` were declared: a row may declare them after its cells'
    /// text.
    declared_after: usize,
    /// A `\trowd` whose row has not ended yet.
    declared: bool,
    row: RowBuild,
    row_header: bool,
}

impl TableBuild {
    fn row_open(&self) -> bool {
        self.declared || !self.row.cells.is_empty()
    }
}

/// Table builders indexed by nesting depth - 1, plus the per-depth pending
/// cell content.
pub struct TableState {
    tables: Vec<TableBuild>,
    cell_blocks: Vec<Vec<Block>>,
    cell_runs: Vec<StyledRun>,
    cell_notes: Vec<Vec<String>>,
    /// Notes referenced from cells deleted as a tracked change (`\cldel`).
    pub deleted_notes: Vec<String>,
}

impl TableState {
    pub fn new() -> Self {
        TableState {
            tables: Vec::new(),
            cell_blocks: vec![Vec::new()],
            cell_runs: vec![StyledRun::default()],
            cell_notes: vec![Vec::new()],
            deleted_notes: Vec::new(),
        }
    }

    /// Deepest depth with a builder or cell content allocated.
    pub fn depth(&self) -> usize {
        self.tables.len().max(self.cell_blocks.len())
    }

    fn table_at(&mut self, depth: usize) -> &mut TableBuild {
        while self.tables.len() < depth {
            self.tables.push(TableBuild::default());
        }
        self.ensure_cell_depth(depth);
        &mut self.tables[depth - 1]
    }

    fn ensure_cell_depth(&mut self, depth: usize) {
        while self.cell_blocks.len() < depth {
            self.cell_blocks.push(Vec::new());
        }
        while self.cell_runs.len() < depth {
            self.cell_runs.push(StyledRun::default());
        }
        while self.cell_notes.len() < depth {
            self.cell_notes.push(Vec::new());
        }
    }

    fn cell_block_at(&mut self, depth: usize) -> &mut Vec<Block> {
        self.ensure_cell_depth(depth);
        &mut self.cell_blocks[depth - 1]
    }

    fn flush_cell_run(&mut self, depth: usize) {
        self.ensure_cell_depth(depth);
        let blocks = &mut self.cell_blocks[depth - 1];
        self.cell_runs[depth - 1].flush(blocks);
    }

    /// `\trowd`: reset the row's declared properties. `pending` is whether
    /// a cell's text came before it, not closed yet.
    pub fn begin_row(&mut self, depth: usize, pending: bool) {
        let t = self.table_at(depth);
        t.row_props.clear();
        t.prop_cursor = 0;
        t.pending_prop = CellProp::default();
        t.declared = true;
        t.declared_after = t.row.cells.len() + usize::from(pending);
        t.row_header = false;
    }

    /// `\trhdr`: the row repeats as a header.
    pub fn mark_header_row(&mut self, depth: usize) {
        self.table_at(depth).row_header = true;
    }

    /// The property slot the next `\cellx` will seal.
    pub fn pending_prop(&mut self, depth: usize) -> &mut CellProp {
        &mut self.table_at(depth).pending_prop
    }

    /// `\cellxN`: seal the pending properties with the right boundary.
    pub fn declare_cell(&mut self, depth: usize, right: i64) {
        let t = self.table_at(depth);
        let mut prop = std::mem::take(&mut t.pending_prop);
        prop.right = right;
        t.row_props.push(prop);
    }

    /// A paragraph ended inside a cell at `depth`.
    pub fn push_cell_paragraph(
        &mut self,
        depth: usize,
        style: Option<BlockStyle>,
        inlines: Vec<Inline>,
    ) {
        self.ensure_cell_depth(depth);
        note_refs(&inlines, &mut self.cell_notes[depth - 1]);
        let blocks = &mut self.cell_blocks[depth - 1];
        let run = &mut self.cell_runs[depth - 1];
        if let Some(style) = style {
            run.push(style, inlines, blocks);
        } else {
            run.flush(blocks);
            if !inlines_are_empty(&inlines) {
                blocks.push(Block::Paragraph(inlines));
            }
        }
    }

    /// Whether unfinished cell content is pending at `depth`.
    pub fn has_pending_cell(&mut self, depth: usize) -> bool {
        self.flush_cell_run(depth);
        // A code paragraph's text keeps no note reference.
        !self.cell_block_at(depth).is_empty() || !self.cell_notes[depth - 1].is_empty()
    }

    /// Whether tables nested deeper than `cell` wait for it to close.
    pub fn has_nested(&mut self, cell: usize) -> bool {
        (cell + 1..=self.depth()).any(|depth| {
            self.has_partial_row(depth)
                || self.tables.get(depth - 1).is_some_and(|t| !t.rows.is_empty())
        })
    }

    /// Whether a row at `depth` is partially built (pending cell content or
    /// already-closed cells awaiting their `\row`).
    pub fn has_partial_row(&mut self, depth: usize) -> bool {
        self.has_pending_cell(depth)
            || self.tables.get(depth - 1).is_some_and(|t| !t.row.cells.is_empty())
    }

    /// Whether a row at `depth` was declared, or a cell of it closed, and it
    /// has not ended.
    pub fn row_open(&self, depth: usize) -> bool {
        self.tables.get(depth - 1).is_some_and(TableBuild::row_open)
    }

    /// The blocks of the cell being built at `depth`, an open run aside.
    pub fn cell_blocks(&mut self, depth: usize) -> usize {
        self.cell_block_at(depth).len()
    }

    /// Set the cells and tables nested deeper than `cell` aside, for a text
    /// box to nest its own there.
    pub fn set_aside(&mut self, cell: usize) -> TableState {
        self.ensure_cell_depth(cell);
        TableState {
            tables: self.tables.split_off(cell.min(self.tables.len())),
            cell_blocks: self.cell_blocks.split_off(cell),
            cell_runs: self.cell_runs.split_off(cell),
            cell_notes: self.cell_notes.split_off(cell),
            deleted_notes: Vec::new(),
        }
    }

    /// Put back what [`Self::set_aside`] took, the box's own closed.
    pub fn put_back(&mut self, cell: usize, aside: TableState) {
        self.tables.truncate(cell);
        self.cell_blocks.truncate(cell);
        self.cell_runs.truncate(cell);
        self.cell_notes.truncate(cell);
        self.tables.extend(aside.tables);
        self.cell_blocks.extend(aside.cell_blocks);
        self.cell_runs.extend(aside.cell_runs);
        self.cell_notes.extend(aside.cell_notes);
    }

    /// Close everything nested deeper than `cell` into it, rows and cells
    /// left open too, innermost first.
    pub fn close_deeper(&mut self, cell: usize) -> Result<(), ConvertError> {
        for depth in (cell + 1..=self.depth()).rev() {
            if self.row_open(depth) {
                if self.has_pending_cell(depth) {
                    self.end_cell(depth, None, Vec::new())?;
                }
                self.end_row(depth);
            }
            self.close_into_cell(depth)?;
        }
        Ok(())
    }

    /// Move what is finished deeper than `cell` into it: tables, and cell
    /// content of no row.
    pub fn settle(&mut self, cell: usize) -> Result<(), ConvertError> {
        for depth in (cell + 1..=self.depth()).rev() {
            if self.row_open(depth) {
                self.flush_into_cell(depth, depth - 1)?;
            } else {
                self.close_into_cell(depth)?;
            }
        }
        Ok(())
    }

    /// Close `depth` into the enclosing cell: its finished table, then cell
    /// content there of no row, which is that cell's own.
    fn close_into_cell(&mut self, depth: usize) -> Result<(), ConvertError> {
        self.flush_into_cell(depth, depth - 1)?;
        self.flush_cell_run(depth);
        let blocks = std::mem::take(&mut self.cell_blocks[depth - 1]);
        if !blocks.is_empty() {
            self.flush_cell_run(depth - 1);
            self.cell_blocks[depth - 2].extend(blocks);
        }
        let notes = std::mem::take(&mut self.cell_notes[depth - 1]);
        self.cell_notes[depth - 2].extend(notes);
        Ok(())
    }

    /// `\cell` / `\nestcell`: close the cell, folding in any completed
    /// deeper table.
    pub fn end_cell(
        &mut self,
        depth: usize,
        style: Option<BlockStyle>,
        inlines: Vec<Inline>,
    ) -> Result<(), ConvertError> {
        self.push_cell_paragraph(depth, style, inlines);
        self.flush_cell_run(depth);
        // Deeper tables belong inside this cell, a row left open too.
        self.close_deeper(depth)?;
        let blocks = std::mem::take(self.cell_block_at(depth));
        let notes = std::mem::take(&mut self.cell_notes[depth - 1]);
        let t = self.table_at(depth);
        let prop = t.row_props.get(t.prop_cursor).copied().unwrap_or_default();
        t.prop_cursor += 1;
        t.row.cells.push(CellBuild { blocks, prop, notes });
        Ok(())
    }

    /// `\row` / `\nestrow`: close the row (its last cell must already be
    /// closed by the caller).
    pub fn end_row(&mut self, depth: usize) {
        let t = self.table_at(depth);
        let mut row = std::mem::take(&mut t.row);
        row.header = t.row_header;
        // Properties declared after the cells' text are the row's too, so
        // only its end settles which cells they belong to.
        if t.declared_after > 0 && t.declared_after == row.cells.len() {
            for (cell, prop) in row.cells.iter_mut().zip(&t.row_props) {
                cell.prop = *prop;
            }
        }
        t.declared_after = 0;
        t.declared = false;
        t.prop_cursor = 0;
        // A row that declares nothing keeps the last one's layout, but a
        // deletion belongs to the row it was declared for.
        for prop in t.row_props.iter_mut().chain([&mut t.pending_prop]) {
            prop.deleted = false;
        }
        if !row.cells.is_empty() {
            t.rows.push(row);
        }
    }

    /// Take the finished table at `depth` as a block, if it has any rows.
    pub fn take_table(&mut self, depth: usize) -> Result<Option<Block>, ConvertError> {
        if self.tables.len() < depth || self.tables[depth - 1].rows.is_empty() {
            return Ok(None);
        }
        // A row still being built is not the finished table's.
        let open = &mut self.tables[depth - 1];
        let t = if open.row_open() {
            TableBuild { rows: std::mem::take(&mut open.rows), ..TableBuild::default() }
        } else {
            std::mem::take(open)
        };
        let mut notes: Vec<Vec<Vec<String>>> = Vec::new();
        let rows = t
            .rows
            .into_iter()
            .map(|r| {
                let (cells, row_notes) =
                    r.cells.into_iter().map(|c| ((c.blocks, c.prop), c.notes)).unzip();
                notes.push(row_notes);
                GridRow { cells, header: r.header }
            })
            .collect();
        let mut deleted = Vec::new();
        let table = build_edge_table(rows, &mut deleted)?;
        for (row, cell) in deleted {
            self.deleted_notes.append(&mut notes[row][cell]);
        }
        // A nested table's notes are its outer cell's too.
        if depth > 1 {
            self.cell_notes[depth - 2].extend(notes.into_iter().flatten().flatten());
        }
        Ok(table)
    }

    /// Build a finished table at `depth` into cell blocks one level up.
    fn flush_into_cell(&mut self, depth: usize, into: usize) -> Result<(), ConvertError> {
        if let Some(block) = self.take_table(depth)? {
            self.flush_cell_run(into);
            self.cell_block_at(into).push(block);
        }
        Ok(())
    }

    /// Collapse any finished tables nested deeper than `cell` outward into
    /// their parent cells.
    pub fn collapse_nested(&mut self, cell: usize) -> Result<(), ConvertError> {
        for depth in (cell + 1..=self.tables.len()).rev() {
            self.flush_into_cell(depth, depth - 1)?;
        }
        Ok(())
    }
}

/// The notes referenced from `inlines`.
pub fn note_refs(inlines: &[Inline], out: &mut Vec<String>) {
    for inline in inlines {
        match inline {
            Inline::NoteRef(id) => out.push(id.clone()),
            Inline::Link { content, .. } => note_refs(content, out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_paragraphs_are_grouped_within_one_cell() {
        let mut state = TableState::new();
        state.begin_row(1, false);
        state.declare_cell(1, 1000);
        state.push_cell_paragraph(1, Some(BlockStyle::Code), vec![Inline::plain("first")]);
        state.end_cell(1, Some(BlockStyle::Code), vec![Inline::plain("second")]).unwrap();
        state.end_row(1);

        let Block::Table(table) = state.take_table(1).unwrap().unwrap() else {
            panic!("expected a table")
        };
        let crate::model::CellSlot::Origin(cell) = &table.grid[0][0] else {
            panic!("expected an origin cell")
        };
        let [Block::CodeBlock { text, .. }] = &cell.blocks[..] else {
            panic!("unexpected cell blocks: {:?}", cell.blocks)
        };
        assert_eq!(text, "first\nsecond");
    }
}
