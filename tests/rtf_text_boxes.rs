//! An RTF text box anchored in a table cell stays in its cell
//! (lawkitt/mdoc#1446). Its deleted cells are in `tracked_deletions.rs`.

use anydoc::{Format, to_markdown_bytes};

fn markdown(src: &str) -> String {
    to_markdown_bytes(src.as_bytes(), Format::Rtf).unwrap()
}

/// A text box holding `text`.
fn text_box(text: &str) -> String {
    format!(r"{{\shp{{\*\shpinst{{\shptxt {text}}}}}}}")
}

/// A two-row table whose last cell holds `content`.
fn in_cell(content: &str) -> String {
    markdown(&format!(
        r"{{\rtf1 \trowd\cellx3000\cellx6000\pard\intbl Party\cell Role\cell\row\trowd\cellx3000\cellx6000\pard\intbl Landlord\cell {content}\cell\row\pard End.\par}}"
    ))
}

fn holds(markdown: &str, texts: &[&str]) {
    for text in texts {
        assert!(markdown.contains(text), "{text} in {markdown}");
    }
}

/// The box's own `\pard` and `\par` ended the row, and the cells closed
/// before it were lost.
#[test]
fn a_text_box_in_a_table_cell_stays_in_it() {
    let one = text_box(r"\pard\plain Box\par");
    let mut failures = Vec::new();
    for (content, cell) in [
        (format!("Owner{one} signs"), "Box<br>Owner signs"),
        (format!("Owner{} signs", text_box(r"\pard Box")), "Box<br>Owner signs"),
        (
            format!("Owner{one}{} signs", text_box(r"Two\par Three\par")),
            "Box<br>Two<br>Three<br>Owner signs",
        ),
        (
            format!("Owner{} signs", text_box(&format!(r"\pard Box{one}\par"))),
            "Box<br>Box<br>Owner signs",
        ),
        (format!(r"Owner\par{one}Tenant"), "Owner<br>Box<br>Tenant"),
        // `\intbl` on the box's paragraphs names its cell.
        (format!("Owner{} signs", text_box(r"\pard\intbl Box\par")), "Box<br>Owner signs"),
        (format!("Owner{} signs", text_box(r"\pard\intbl Box")), "Box<br>Owner signs"),
        (
            format!("Owner{} signs", text_box(r"\pard\intbl First\par\pard Second\par")),
            "First<br>Second<br>Owner signs",
        ),
        // An object's one-paragraph result is part of the line.
        (r"Owner {\object{\*\objdata 00}{\result \pard E}} signs".into(), "Owner E signs"),
        (
            r"Owner{\object{\*\objdata 00}{\result \pard First\par Second}} signs".into(),
            "First<br>Second<br>Owner signs",
        ),
        (
            format!(
                r#"{{\field{{\*\fldinst HYPERLINK "https://example.com"}}{{\fldrslt Owner{one}}}}} signs"#
            ),
            "Box<br>[Owner](https://example.com) signs",
        ),
    ] {
        let markdown = in_cell(&content);
        let table = format!("| Party | Role |\n| --- | --- |\n| Landlord | {cell} |\n\nEnd.\n");
        if markdown != table {
            failures.push(format!("{content}\n{markdown}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn a_text_box_in_the_first_row_stays_in_its_cell() {
    let markdown = markdown(&format!(
        r"{{\rtf1 \trowd\cellx3000\cellx6000\pard\intbl Landlord\cell Owner{}\cell\row\pard End.\par}}",
        text_box(r"\pard\plain Box\par")
    ));
    holds(&markdown, &["| Landlord | Box<br>Owner |"]);
}

#[test]
fn a_text_box_in_a_nested_cell_stays_in_it() {
    let markdown = in_cell(&format!(
        r"Outer\par\pard\intbl\itap2 Inner{}\nestcell Next\nestcell{{\*\nesttableprops\trowd\cellx1000\cellx2000\nestrow}}\pard\intbl\itap1 Tail",
        text_box(r"\pard\plain Box\par")
    ));
    holds(&markdown, &["Party", "Landlord", "Outer", "Box<br>Inner", "Next", "Tail", "End."]);
}

#[test]
fn a_table_in_a_text_box_in_a_cell_stays_in_it() {
    let markdown = in_cell(&format!(
        "Owner{} signs",
        text_box(
            r"\pard First\par\trowd\cellx1000\cellx2000\pard\intbl Inner\cell Next\cell\row\pard Middle\par\trowd\cellx1000\pard\intbl Last\cell\row\pard Tail\par"
        )
    ));
    holds(
        &markdown,
        &["| Landlord | First<br>Inner<br>Next<br>Middle<br>Last<br>Tail<br>Owner signs |"],
    );
}

#[test]
fn an_unclosed_row_in_a_text_box_keeps_its_nested_table() {
    let markdown = in_cell(&format!(
        "Owner{} signs",
        text_box(
            r"\trowd\cellx1000\cellx2000\pard\intbl First\cell\pard\intbl\itap2 Inner\nestcell{\*\nesttableprops\trowd\cellx1000\nestrow}"
        )
    ));
    holds(&markdown, &["| Landlord | First<br>Inner<br>Owner signs |"]);
}

#[test]
fn a_text_box_between_nested_cells_and_their_row_end_leaves_the_row_open() {
    let markdown = in_cell(&format!(
        r"\pard\intbl\itap2 First\nestcell Second\nestcell\pard\intbl\itap1 Owner{}\pard\intbl\itap2{{\*\nesttableprops\trowd\cellx1000\cellx2000\nestrow}}\pard\intbl\itap1 ",
        text_box(r"\pard\intbl\itap1\trowd\cellx1000\pard\intbl Box\cell\row")
    ));
    holds(&markdown, &["First", "Second", "Owner", "Box", "Landlord", "End."]);
}

#[test]
fn an_object_result_in_a_code_block_in_a_cell_leaves_it_whole() {
    let markdown = markdown(
        r"{\rtf1{\stylesheet{\s1 Source Code;}}\trowd\cellx3000\cellx6000\pard\intbl Owner\cell\pard\intbl\s1 line1\par line2 {\object{\*\objdata 00}{\result \pard X}}\cell\row\pard End.\par}",
    );
    holds(&markdown, &["`line1 line2 X`"]);
}

#[test]
fn an_equation_that_ends_with_its_text_box_stays_in_it() {
    let markdown =
        in_cell(&format!("Owner{} signs", text_box(r"\pard Box \mmath{\*\moMath{\mr x}}")));
    holds(&markdown, &["| Landlord | Box $x$<br>Owner signs |"]);
}

#[test]
fn a_text_box_unclosed_after_a_row_in_it_keeps_the_anchor_in_its_cell() {
    let markdown = markdown(
        r"{\rtf1 \trowd\cellx3000\cellx6000\pard\intbl Party\cell Role\cell\row\trowd\cellx3000\cellx6000\pard\intbl Landlord\cell Owner{\shp{\*\shpinst{\shptxt \pard\intbl Box{\shp{\*\shpinst{\shptxt \pard\intbl Two",
    );
    holds(&markdown, &["| Landlord | Two<br>Box<br>Owner |"]);
}

#[test]
fn an_unclosed_text_box_in_a_cell_keeps_the_row() {
    let markdown = markdown(
        r"{\rtf1 \trowd\cellx3000\cellx6000\pard\intbl Party\cell Role\cell\row\trowd\cellx3000\cellx6000\pard\intbl Landlord\cell Owner{\shp{\*\shpinst{\shptxt \pard Box\par Rest",
    );
    holds(&markdown, &["Party", "| Landlord | Box<br>Rest<br>Owner |"]);
}

#[test]
fn a_text_box_outside_a_table_is_body_text() {
    let src = r"{\rtf1 Before\par Anchor{\shp{\*\shpinst{\shptxt \pard Box\par}}} text\par}";
    let markdown = markdown(src);
    assert_eq!(markdown, "Before\n\nAnchorBox\n\ntext\n");
}
