//! Tracked changes in synthetic Word 97 documents.

#[path = "common/doc.rs"]
mod doc;

use doc::{DELETE, Run, document, run, table_document, u32_at, with_streams};

const INVERT_DELETE: [u8; 3] = [0x00, 0x08, 0x81];

fn markdown(runs: &[Run<'_>], prcs: &[&[u8]]) -> String {
    anydoc::to_markdown_bytes(&document(runs, prcs), anydoc::Format::Doc).unwrap()
}

#[test]
fn deleted_text_is_omitted_but_insertions_and_strikethrough_remain() {
    let output = markdown(
        &[
            run("old", &DELETE),
            run("also old", &INVERT_DELETE),
            run("new", &[1, 8, 1]),
            run("discard", &[1, 8, 1, 0, 8, 1]),
            run(" ", &[]),
            run("strike", &[0x37, 8, 1]),
            run("\r", &[]),
        ],
        &[],
    );
    assert_eq!(output.trim(), "new ~~strike~~");
}

#[test]
fn deletion_toggles_use_the_default_revision_state() {
    let runs = [
        run("off", &[0, 8, 0]),
        run("same", &[0, 8, 0x80]),
        run("inverse", &INVERT_DELETE),
        run("on", &DELETE),
        run("default", &[]),
        run("\r", &[0, 8, 0]),
    ];
    assert_eq!(markdown(&runs, &[]).trim(), "offsamedefault");
}

#[test]
fn piece_modifiers_override_character_runs() {
    let runs = [
        Run { text: "old", chpx: &[], prm: (1 << 8) | (0x41 << 1) },
        Run { text: "keep", chpx: &DELETE, prm: 1 },
        Run { text: "discard", chpx: &[], prm: 3 },
        run("\r", &[]),
    ];
    assert_eq!(markdown(&runs, &[&[0, 8, 0], &DELETE]).trim(), "keep");
}

#[test]
fn piece_toggles_do_not_invert_direct_formatting() {
    let runs = [
        Run { text: "keep", chpx: &DELETE, prm: (0x80 << 8) | (0x41 << 1) },
        Run { text: "old", chpx: &DELETE, prm: 1 },
        run("\r", &[]),
    ];
    assert_eq!(markdown(&runs, &[&INVERT_DELETE]).trim(), "keep");
}

#[test]
fn unicode_positions_and_deleted_paragraph_marks() {
    let runs = [run("当前😀", &[]), run("旧内容𠀀\r", &DELETE), run("正文𠀀\r", &[])];
    assert_eq!(markdown(&runs, &[]).trim(), "当前😀正文𠀀");
}

#[test]
fn deleted_field_delimiters_do_not_leave_a_field_open() {
    let runs = [
        run("before ", &[]),
        run("\u{13} DATE \u{14}obsolete\u{15}", &DELETE),
        run("after\r", &[]),
    ];
    assert_eq!(markdown(&runs, &[]).trim(), "before after");
    let runs = [run("\u{13} DATE \u{14}", &[]), run("old\u{15}", &DELETE), run("after\r", &[])];
    assert_eq!(markdown(&runs, &[]).trim(), "after");
    let runs = [
        run("\u{13} IF 1 = 1 \u{14}kept ", &[]),
        run("\u{13} DATE \u{14}old\u{15}", &DELETE),
        run("result\u{15} after\r", &[]),
    ];
    assert_eq!(markdown(&runs, &[]).trim(), "kept result after");
}

#[test]
fn deleted_cell_content_does_not_merge_neighboring_cells() {
    let runs = [run("left\u{7}", &[]), run("old\u{7}", &DELETE), run("right\u{7}", &[])];
    let output = markdown(&runs, &[]);
    assert!(!output.contains("old"));
    assert!(output.contains("| left |  | right |"), "{output}");
}

#[test]
fn deleted_cells_preserve_columns_across_rows() {
    let runs = [
        run("A\u{7}", &[]),
        run("B\u{7}", &[]),
        run("\u{7}", &[]),
        run("old\u{7}", &DELETE),
        run("C\u{7}", &[]),
        run("\u{7}", &DELETE),
    ];
    let cell: &[u8] = &[0x16, 0x24, 1];
    let row: &[u8] = &[0x16, 0x24, 1, 0x17, 0x24, 1];
    let bytes = table_document(&runs, &[cell, cell, row, cell, cell, row]);
    let output = anydoc::to_markdown_bytes(&bytes, anydoc::Format::Doc).unwrap();
    assert!(output.contains("| A | B |"), "{output}");
    assert!(output.contains("|  | C |"), "{output}");
    assert!(!output.contains("old"));
}

#[test]
fn deleted_inner_cell_marks_still_separate_paragraphs() {
    let runs = [run("first", &[]), run("\r", &DELETE), run("second\u{7}", &[])];
    let cell: &[u8] = &[0x16, 0x24, 1];
    let inner: &[u8] = &[0x16, 0x24, 1, 0x4B, 0x24, 1];
    let bytes = table_document(&runs, &[cell, inner, cell]);
    let output = anydoc::to_markdown_bytes(&bytes, anydoc::Format::Doc).unwrap();
    assert!(output.contains("first<br>second"), "{output}");
}

#[test]
fn deleted_note_reference_also_omits_its_body() {
    for deleted in [false, true] {
        let runs = [
            run("text", &[]),
            run("\u{2}", if deleted { &DELETE } else { &[] }),
            run("\r", &[]),
            run("note body\r", &[]),
        ];
        let bytes = with_streams(document(&runs, &[]), |word, table| {
            u32_at(word, 0x4C, 6);
            u32_at(word, 0x50, 10);
            u32_at(word, 0xAA, table.len());
            u32_at(word, 0xAE, 10);
            table.extend_from_slice(&4u32.to_le_bytes());
            table.extend_from_slice(&6u32.to_le_bytes());
            table.extend_from_slice(&1u16.to_le_bytes());
            u32_at(word, 0xB2, table.len());
            u32_at(word, 0xB6, 8);
            table.extend_from_slice(&0u32.to_le_bytes());
            table.extend_from_slice(&10u32.to_le_bytes());
        });
        let doc = anydoc::to_document(&bytes, anydoc::Format::Doc).unwrap();
        assert_eq!(doc.notes.len(), usize::from(!deleted));
        let output = anydoc::to_markdown_bytes(&bytes, anydoc::Format::Doc).unwrap();
        assert_eq!(output.contains("note body"), !deleted, "{output}");
        assert_eq!(output.contains("[^"), !deleted, "{output}");
    }
}

#[test]
fn partial_and_nested_field_deletions_preserve_outer_hyperlinks() {
    let runs = [
        run("\u{13} HYPERLINK \"https://example.com\" \u{14}current ", &[]),
        run("old ", &DELETE),
        run("\u{13} DATE \u{14}obsolete\u{15}", &DELETE),
        run("label\u{15}\r", &[]),
    ];
    assert_eq!(markdown(&runs, &[]).trim(), "[current label](https://example.com)");
}
