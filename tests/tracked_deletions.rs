//! One rule for every reader that knows tracked changes: content a tracked
//! change deletes, and the notes only that content references, never reach
//! the Markdown, and live content always does (lawkitt/mdoc#1330).
//!
//! Every deleted construct below names the made-up Marisol Quenby, and
//! everything live says so.

#[path = "common/doc.rs"]
mod doc;
#[path = "common/docx.rs"]
mod docx;

use anydoc::{Format, to_markdown_bytes};
use doc::{DELETE, document, run, table_document, u32_at, with_streams};
use std::io::{Cursor, Write};

struct Case {
    format: Format,
    construct: &'static str,
    bytes: Vec<u8>,
    /// Live text the Markdown must hold.
    live: &'static [&'static str],
}

#[test]
fn deleted_content_never_reaches_the_markdown_and_live_content_does() {
    let mut failures = Vec::new();
    for case in [docx_cases(), rtf_cases(), doc_cases(), odt_cases()].into_iter().flatten() {
        let Case { format, construct, bytes, live } = case;
        let markdown = to_markdown_bytes(&bytes, format).unwrap();
        // A wrapped or lower-cased name, as in an address, is a leak too.
        let leaked = markdown.to_lowercase();
        if leaked.contains("marisol") || leaked.contains("quenby") {
            failures.push(format!("{format:?}, {construct}: the name leaked\n{markdown}"));
        }
        for text in live {
            if !markdown.contains(text) {
                failures.push(format!("{format:?}, {construct}: {text:?} is gone\n{markdown}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ---------------------------------------------------------------------------
// DOCX

const NAME_RUN: &str = "<w:r><w:t>Marisol Quenby</w:t></w:r>";
const LIVE_RUN: &str = "<w:r><w:t>Live text</w:t></w:r>";
const NOTE_REF: &str = r#"<w:r><w:footnoteReference w:id="1"/></w:r>"#;
const LIVE_REF: &str = r#"<w:r><w:footnoteReference w:id="2"/></w:r>"#;
const CELL_DEL: &str = r#"<w:cellDel w:id="1" w:author="Reviewer"/>"#;

fn footnote(id: u32, content: &str) -> String {
    format!(r#"<w:footnote w:id="{id}"><w:p>{content}</w:p></w:footnote>"#)
}

/// A deleted note (1) and a live one (2).
fn notes() -> String {
    footnote(1, NAME_RUN) + &footnote(2, "<w:r><w:t>Live note</w:t></w:r>")
}

fn w(tag: &str, content: &str) -> String {
    format!(r#"<w:{tag} w:id="9" w:author="Reviewer">{content}</w:{tag}>"#)
}

fn p(content: &str) -> String {
    format!("<w:p>{content}</w:p>")
}

fn tc(tcpr: &str, content: &str) -> String {
    format!("<w:tc><w:tcPr>{tcpr}</w:tcPr><w:p>{content}</w:p></w:tc>")
}

fn tbl(rows: &[&[String]]) -> String {
    let rows: String =
        rows.iter().map(|cells| format!("<w:tr>{}</w:tr>", cells.concat())).collect();
    format!("<w:tbl><w:tblGrid/>{rows}</w:tbl>")
}

fn docx_cases() -> Vec<Case> {
    let case = |construct, body: String, footnotes: String, live| Case {
        format: Format::Docx,
        construct,
        bytes: docx::docx(&body, &footnotes),
        live,
    };
    let live_cell = || tc("", &format!("{LIVE_RUN}{LIVE_REF}"));
    let both: &[&str] = &["Live text", "Live note"];
    let text: &[&str] = &["Live text"];
    let named = format!("{NAME_RUN}{NOTE_REF}");
    vec![
        case(
            "w:del with a note",
            p(&format!("{LIVE_RUN}{LIVE_REF}{}", w("del", &named))),
            notes(),
            both,
        ),
        case(
            "w:moveFrom with a note",
            p(&format!("{LIVE_RUN}{LIVE_REF}{}", w("moveFrom", &named))),
            notes(),
            both,
        ),
        case(
            "w:del inside w:ins",
            p(&format!("{LIVE_RUN}{}", w("ins", &w("del", &named)))),
            notes(),
            text,
        ),
        case(
            "a deleted field",
            p(&format!(
                "{LIVE_RUN}{}",
                w(
                    "del",
                    r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:delInstrText>HYPERLINK "mailto:marisol.quenby@example.com"</w:delInstrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:delText>Marisol</w:delText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#
                )
            )),
            String::new(),
            text,
        ),
        case(
            "a link whose whole label is deleted",
            p(&format!(
                r#"{LIVE_RUN}<w:hyperlink r:id="rIdMail">{}</w:hyperlink>"#,
                w("del", NAME_RUN)
            )),
            String::new(),
            text,
        ),
        case(
            "a deleted run in an equation",
            p(&format!(
                "{LIVE_RUN}<m:oMath><m:r><m:t>x</m:t></m:r>{}</m:oMath>",
                w("del", "<m:r><m:t>MarisolQuenby</m:t></m:r>")
            )),
            String::new(),
            &["Live text", "x"],
        ),
        case("w:cellDel with a note", tbl(&[&[live_cell(), tc(CELL_DEL, &named)]]), notes(), both),
        case(
            "a table in a w:cellDel cell",
            tbl(&[&[
                live_cell(),
                format!(
                    "<w:tc><w:tcPr>{CELL_DEL}</w:tcPr>{}<w:p/></w:tc>",
                    tbl(&[&[tc("", &named)]])
                ),
            ]]),
            notes(),
            both,
        ),
        // Case 1 of lawkitt/mdoc#1330.
        case(
            "an unmarked w:hMerge continuation of a w:cellDel origin, with a note",
            tbl(&[&[
                live_cell(),
                tc(&format!(r#"<w:hMerge w:val="restart"/>{CELL_DEL}"#), NAME_RUN),
                tc("<w:hMerge/>", &named),
                tc("", "<w:r><w:t>Last live</w:t></w:r>"),
            ]]),
            notes(),
            &["Live text", "Live note", "Last live"],
        ),
        case(
            "a deleted w:hMerge continuation of a live origin, with a note",
            tbl(&[&[
                tc(r#"<w:hMerge w:val="restart"/>"#, &format!("{LIVE_RUN}{LIVE_REF}")),
                tc(&format!("<w:hMerge/>{CELL_DEL}"), &named),
            ]]),
            notes(),
            both,
        ),
        case(
            "a note in a w:hMerge continuation, whose origin a deleted cell precedes",
            tbl(&[&[
                tc(CELL_DEL, &named),
                tc(r#"<w:hMerge w:val="restart"/>"#, LIVE_RUN),
                tc("<w:hMerge/>", LIVE_REF),
            ]]),
            notes(),
            both,
        ),
        case(
            "an unmarked w:vMerge continuation of a w:cellDel origin, with a note",
            tbl(&[
                &[live_cell(), tc(&format!(r#"<w:vMerge w:val="restart"/>{CELL_DEL}"#), NAME_RUN)],
                &[tc("", "<w:r><w:t>Last live</w:t></w:r>"), tc("<w:vMerge/>", &named)],
            ]),
            notes(),
            &["Live text", "Live note", "Last live"],
        ),
        case(
            "a note referenced from a deleted note",
            p(&format!("{LIVE_RUN}{}", w("del", r#"<w:r><w:footnoteReference w:id="3"/></w:r>"#))),
            footnote(3, NOTE_REF) + &notes(),
            text,
        ),
        case(
            "a note referenced from deleted text in a live note",
            p(&format!(r#"{LIVE_RUN}<w:r><w:footnoteReference w:id="3"/></w:r>"#)),
            footnote(3, &format!("<w:r><w:t>Live note</w:t></w:r>{}", w("del", &named)))
                + &footnote(1, NAME_RUN),
            both,
        ),
        case(
            "a note referenced from deleted and from live content",
            p(&format!("{LIVE_RUN}{}", w("del", &format!("{NAME_RUN}{LIVE_REF}")))) + &p(LIVE_REF),
            footnote(2, "<w:r><w:t>Live note</w:t></w:r>"),
            both,
        ),
    ]
}

// ---------------------------------------------------------------------------
// RTF

fn rtf_cases() -> Vec<Case> {
    let case = |construct, body: &str, live| Case {
        format: Format::Rtf,
        construct,
        bytes: format!(r"{{\rtf1\ansi {body}}}").into_bytes(),
        live,
    };
    let text: &[&str] = &["Live text"];
    let both: &[&str] = &["Live text", "Live note"];
    // lawkitt/mdoc#1446: a text box anchored in a deleted cell is in it.
    let in_box = |text: &str| {
        format!(r"{{\shp{{\*\shpinst{{\sp{{\sn fHidden}}{{\sv 0}}}}{{\shptxt {text}}}}}}}")
    };
    let rows = r"\trowd\cellx3000\cellx6000\pard\intbl Head\cell Row\cell\row";
    let gone = |content: &str| {
        format!(
            r"{rows}\trowd\cellx3000\cldel\cellx6000\cellx9000\pard\intbl Live text{{\footnote Live note}}\cell {content}\cell Last live\cell\row\pard After\par"
        )
    };
    // The second cell of a table in a box in a live cell, deleted and left
    // open, holding `content`.
    let left_open = |content: &str| {
        let open = in_box(&format!(
            r"\trowd\cellx2000\cldel\cellx4000{{\pard\intbl Box live\cell}}{content}"
        ));
        format!(
            r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{open}\cell\row\pard After\par"
        )
    };
    let kept: &[&str] = &["Head", "Live text", "Kept", "Box live", "After"];
    let around: &[&str] =
        &["Head", "Row", "| Live text[^1] |  | Last live |", "Live note", "After"];
    vec![
        case(
            r"a text box in a \cldel cell",
            &gone(&format!("Marisol{} Quenby", in_box(r"\pard\plain Quenby\par"))),
            around,
        ),
        case(
            r"a text box with no paragraph mark in a \cldel cell",
            &gone(&format!("Marisol{} Quenby", in_box(r"\pard\plain Quenby"))),
            around,
        ),
        case(
            r"several text boxes in a \cldel cell, one in another",
            &gone(&format!(
                "Marisol{}{} Quenby\\par Marisol",
                in_box(r"\pard\plain Quenby\par Marisol\par"),
                in_box(&format!(r"\pard\plain Quenby{} Marisol\par", in_box(r"\pard Quenby\par")))
            )),
            around,
        ),
        case(
            r"notes in and beside a text box in a \cldel cell",
            &gone(&format!(
                r"Marisol{{\footnote Quenby}}{}{{\footnote\ftnalt Quenby}}",
                in_box(r"\pard\plain Marisol{\footnote Quenby}\par")
            )),
            around,
        ),
        case(
            r"a table in a text box in a \cldel cell",
            &gone(&format!(
                "Marisol{} Quenby",
                in_box(
                    r"\pard Quenby\par\trowd\cellx2000\cellx4000\pard\intbl Marisol\cell Quenby{\footnote Quenby}\cell\row\pard Marisol\par"
                )
            )),
            around,
        ),
        case(
            r"an object result with paragraphs in a \cldel cell",
            &gone(
                r"Marisol{\object\objemb{\*\objdata 00}{\result \pard\plain Quenby\par Marisol}} Quenby",
            ),
            around,
        ),
        case(
            r"a text box in a cell whose \cldel comes after its text",
            &format!(
                r"{rows}\pard\intbl Live text\cell Marisol{} Quenby\cell{{\trowd\cellx3000\cldel\cellx6000\row}}\pard After\par",
                in_box(r"\pard\plain Quenby{\footnote Quenby}\par")
            ),
            &["Head", "| Live text |  |", "After"],
        ),
        case(
            r"a text box in a nested cell whose \cldel comes after its text",
            &format!(
                r"{rows}\trowd\cellx9000\pard\intbl Live text\par\pard\intbl\itap2 Inner live\nestcell Marisol{} Quenby\nestcell{{\*\nesttableprops\trowd\cellx3000\cldel\cellx6000\nestrow}}\pard\intbl\itap2 Second\nestcell Row live\nestcell{{\*\nesttableprops\trowd\cellx3000\cellx6000\nestrow}}\pard\intbl\itap1 Outer live\cell\row\pard After\par",
                in_box(r"\pard\plain Quenby{\footnote Quenby}\par")
            ),
            &["Head", "Live text", "Inner live", "Second", "Row live", "Outer live", "After"],
        ),
        case(
            r"a deleted cell of a table in a text box in a live cell",
            &format!(
                r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{}\cell\row\pard After\par",
                in_box(
                    r"\trowd\cellx2000\cldel\cellx4000\pard\intbl Box live\cell Marisol{\footnote Quenby}\cell\row\pard Box end\par"
                )
            ),
            &["Head", "Live text", "Kept", "Box live", "Box end", "After"],
        ),
        case(
            r"an unclosed deleted cell of a table in a text box in a live cell",
            &format!(
                r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{}\cell\row\pard After\par",
                in_box(
                    r"\trowd\cellx2000\cldel\cellx4000\pard\intbl Box live\cell {\pard\intbl Marisol{\footnote Quenby}}"
                )
            ),
            &["Head", "Live text", "Kept", "Box live", "After"],
        ),
        case(
            r"a nested table in an unclosed deleted cell of a table in a text box",
            &format!(
                r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{}\cell\row\pard After\par",
                in_box(
                    r"\trowd\cellx2000\cldel\cellx4000\pard\intbl Box live\cell\pard\intbl\itap2 Marisol{\footnote Quenby}\nestcell{\*\nesttableprops\trowd\cellx1000\nestrow}"
                )
            ),
            &["Head", "Live text", "Kept", "Box live", "After"],
        ),
        case(
            r"an equation that ends with a text box in an unclosed deleted cell of its table",
            &format!(
                r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{}\cell\row\pard After\par",
                in_box(
                    r"\trowd\cellx2000\cldel\cellx4000\pard\intbl Box live\cell\mmath{\*\moMath{\mr Marisol}}"
                )
            ),
            &["Head", "Live text", "Kept", "Box live", "After"],
        ),
        case(
            r"an unclosed text box in an unclosed deleted cell",
            r"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text\cell Marisol{\footnote Quenby}{\shp{\*\shpinst{\shptxt \pard\intbl Marisol{\footnote Quenby}",
            text,
        ),
        case(
            r"a footnote of its own paragraph in a deleted cell left open",
            &left_open(r"\pard\intbl Marisol{\footnote \pard\plain Quenby}"),
            kept,
        ),
        case(
            r"only a footnote in a deleted cell left open, in a group",
            &left_open(r"{\pard\intbl {\footnote \pard\plain Quenby}}"),
            kept,
        ),
        case(
            r"an equation in a deleted cell left open, in a group",
            &left_open(r"{\pard\intbl \mmath{\*\moMath{\mr Marisol}}}"),
            kept,
        ),
        case(
            r"an object result in a deleted cell left open, in a group",
            &left_open(r"{\pard\intbl {\object{\*\objdata 00}{\result \pard Marisol}}}"),
            kept,
        ),
        case(
            r"a space after the text of a deleted cell left open, in a group",
            &left_open(r"{\pard\intbl Marisol} "),
            kept,
        ),
        case(
            r"text before its \intbl in a deleted cell left open",
            &left_open(r"\pard Marisol\intbl"),
            kept,
        ),
        case(
            r"text before its \intbl in a deleted cell left open, in a group",
            &left_open(r"{\pard Marisol\intbl}"),
            kept,
        ),
        case(
            r"text of a group of its own paragraph in a deleted cell left open",
            &left_open(r"\pard\intbl {\pard\plain Marisol} Quenby"),
            kept,
        ),
        case(
            r"an object result of its cell's group in a deleted cell left open",
            &left_open(r"{\pard\intbl \object{\*\objdata 00}\result \pard Marisol}"),
            kept,
        ),
        case(
            r"an unclosed equation in a deleted cell left open",
            r"\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{\shp{\*\shpinst{\shptxt \trowd\cellx2000\cldel\cellx4000{\pard\intbl Box live\cell}{\pard\intbl \mmath{\*\moMath{\mr Marisol}}",
            &["Live text", "Kept", "Box live"],
        ),
        case(
            r"an object result of no group in a deleted cell",
            &left_open(r"\pard\intbl \object{\*\objdata 00}\result \pard Marisol\par\cell\row"),
            kept,
        ),
        case(
            r"live text of a text box before an empty group of an open deleted cell",
            &left_open(r"\pard Box end {\deleted\pard\intbl Marisol\par}"),
            &["Head", "Live text", "Kept", "Box live", "Box end", "After"],
        ),
        case(
            r"a suppressed text box of no group, in a deleted cell",
            r"}}\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text\cell Marisol \*\shpinst \shptxt \pard {\b Quenby} Quenby}\cell\row\pard After\par",
            &["Live text", "After"],
        ),
        case(
            r"live text of a box in a nested cell, its state shallower than the cell",
            r"\trowd\cellx6000\pard\intbl\itap2 Nested live{\pard\intbl\itap1\shptxt \trowd\cellx1000\cldel\cellx2000\pard\intbl Box live\cell\pard Box end}\nestcell{\*\nesttableprops\trowd\cellx3000\nestrow}\pard\intbl\itap1\cell\row",
            &["Nested live", "Box live", "Box end"],
        ),
        case(
            r"an equation of its own paragraph in a deleted cell left open",
            &left_open(r"\pard\intbl {\mmath\pard{\*\moMath{\mr Marisol}}}\pard"),
            kept,
        ),
        case(
            r"text of a deleted cell after a paragraph its groups began",
            &left_open(r"\pard Box end{{\par\pard Marisol}\intbl}"),
            &["Head", "Live text", "Kept", "Box live", "Box end", "After"],
        ),
        case(
            r"an object result of a group of its own paragraph in a deleted cell left open",
            &left_open(r"\pard\intbl {\pard \object{\*\objdata 00}\result \pard Marisol}\pard"),
            kept,
        ),
        case(
            r"text before a box of its group in a deleted cell left open",
            &left_open(r"\pard\intbl {\pard Marisol \shptxt \pard Box end}\pard"),
            kept,
        ),
        case(
            r"nested text of no row in a deleted cell left open",
            &left_open(r"\pard\intbl\itap2 Marisol{\footnote Quenby}"),
            kept,
        ),
        case(
            r"a nested table in an unclosed cell whose \cldel comes after it",
            r"\pard\intbl Live text\cell\pard\intbl\itap2 Marisol{\footnote Quenby}\nestcell{\*\nesttableprops\trowd\cellx1000\nestrow}\pard\intbl\itap1{\trowd\cellx3000\cldel\cellx6000\row}\pard\par",
            text,
        ),
        case(
            r"a text box of no group, in a deleted cell",
            r"}}\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text\cell Marisol \shptxt \pard {\b Quenby} Quenby}\cell\row\pard After\par",
            &["Live text", "After"],
        ),
        case(
            r"a nested row left open in a deleted cell",
            r"\trowd\cellx3000\cldel\cellx6000\cellx9000\pard\intbl Live text\cell\pard\intbl\itap2 Marisol\nestcell{\*\nesttableprops\trowd\cellx1000\nestrow}\pard\intbl\itap2 Quenby{\footnote Quenby}\nestcell\pard\intbl\itap1\cell\pard\intbl Last live\cell\row\pard\par",
            &["Live text", "Last live"],
        ),
        case(
            r"live text of a text box after an open row of it that ends in a deleted cell",
            &format!(
                r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{}\cell\row\pard After\par",
                in_box(r"\trowd\cellx2000\cldel\cellx4000\pard\intbl Box live\cell\pard Box end")
            ),
            &["Head", "Live text", "Kept", "Box live", "Box end", "After"],
        ),
        case(
            r"live text of an outer row in a text box, an inner row left open in a deleted cell",
            &format!(
                r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{}\cell\row\pard After\par",
                in_box(
                    r"\trowd\cellx3000\cellx6000\pard\intbl Box live\cell\pard\intbl\itap2\trowd\cellx1000\cldel\cellx2000 Inner live\nestcell Marisol\nestcell\pard\intbl\itap1 Outer live"
                )
            ),
            &["Head", "Live text", "Kept", "Box live", "Inner live", "Outer live", "After"],
        ),
        case(
            r"a text box between nested cells and the \cldel of their row",
            &format!(
                r"{rows}\trowd\cellx6000\pard\intbl\itap2 Inner live\nestcell Marisol{{\footnote Quenby}}\nestcell\pard\intbl\itap1 Live text{}\pard\intbl\itap2{{\*\nesttableprops\trowd\cellx2000\cldel\cellx4000\nestrow}}\pard\intbl\itap1\cell\row\pard After\par",
                in_box(r"\pard Box live\par")
            ),
            &["Head", "Inner live", "Live text", "Box live", "After"],
        ),
        case(
            r"a nested table in an unclosed deleted cell",
            r"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text\cell\pard\intbl\itap2 Marisol{\footnote Quenby}\nestcell{\*\nesttableprops\trowd\cellx1000\nestrow}",
            text,
        ),
        case(
            r"body text between a row's \cldel and its cells",
            &format!(
                r"{rows}\trowd\cldel\cellx3000\cellx6000\pard Live text\par\pard\intbl Marisol\cell Last live\cell\row\pard After\par"
            ),
            &["Head", "Live text", "Last live", "After"],
        ),
        case(
            r"a deleted text box in a live cell",
            &format!(
                r"{rows}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell Kept{{\deleted {}}} too\cell\row\pard After\par",
                in_box(r"\pard\plain Marisol{\footnote Quenby}\par")
            ),
            &["Head", "| Live text | Kept too |", "After"],
        ),
        case(r"\deleted run", r"Live text {\deleted Marisol Quenby}\par", text),
        case(r"\deleted paragraph", r"Live text\par {\deleted Marisol Quenby\par}", text),
        case(
            "a deleted list label",
            r"\pard{\listtext {\deleted Marisol Quenby}\tab}Live text\par",
            text,
        ),
        case(
            "a deleted link target",
            r#"{\field{\*\fldinst {\deleted HYPERLINK "mailto:marisol.quenby@example.com"}}{\fldrslt Live text}}\par"#,
            text,
        ),
        case(
            "a deleted footnote reference",
            r"Live text{\footnote Live note}{\deleted\super\chftn{\footnote\pard\plain{\super\chftn} Marisol Quenby}}\par",
            both,
        ),
        case(
            "a deleted footnote reference, its own text unmarked",
            r"Live text{\footnote Live note}{\deleted\super\chftn{\footnote\pard\plain\deleted0 Marisol {\footnote Quenby}}}\par",
            both,
        ),
        case(
            r"\cldel before the cell text",
            r"\trowd\cellx3000\cldel\cellx6000 \pard\intbl Live text\cell Marisol Quenby\cell\row\pard\par",
            text,
        ),
        // Case 2 of lawkitt/mdoc#1330.
        case(
            r"\cldel after the cell text",
            r"\pard\intbl Live text\cell Marisol Quenby\cell{\trowd\cellx3000\cldel\cellx6000\row}\pard\par",
            text,
        ),
        case(
            r"\cldel before and after the cell text",
            r"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text\cell Marisol Quenby\cell{\trowd\cellx3000\cldel\cellx6000\row}\pard\par",
            text,
        ),
        case(
            r"\cldel after the cell text, the last cell unclosed",
            r"\pard\intbl Live text\cell Marisol Quenby{\trowd\cellx3000\cldel\cellx6000\row}\pard\par",
            text,
        ),
        case(
            r"\cldel after the text of one row, the next row live",
            r"\pard\intbl Live text\cell Marisol Quenby\cell{\trowd\cellx3000\cldel\cellx6000\row}\pard\intbl Second\cell Row live\cell{\trowd\cellx3000\cellx6000\row}\pard\par",
            &["Live text", "Second", "Row live"],
        ),
        case(
            r"\cldel of one row, the next with no properties of its own",
            r"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text\cell Marisol Quenby\cell\row\pard\intbl Second\cell Row live\cell\row\pard\par",
            &["Live text", "Second", "Row live"],
        ),
        case(
            r"\cldel of a row a new \trowd cuts short",
            r"\trowd\cldel\cellx3000\cellx6000\pard\intbl Marisol Quenby\cell\trowd\cellx3000\cellx6000\pard\intbl Live text\cell\row\pard\par",
            text,
        ),
        case(
            r"\cldel of a row a new \trowd cuts short, the cell after it unclosed",
            r"\trowd\cldel\cellx3000\cellx6000\pard\intbl Marisol Quenby\cell\trowd\cellx3000\cellx6000\pard\intbl Live text\row\pard\par",
            text,
        ),
        case(
            r"\cldel of a \trowd that cuts a row short, the cell after it unclosed",
            r"\trowd\cellx3000\cellx6000\pard\intbl Live text\cell\trowd\cldel\cellx3000\cellx6000\pard\intbl Marisol Quenby\row\pard\par",
            text,
        ),
        case(
            r"\cldel after \nestcell, the next nested row live",
            r"\trowd\cellx9000\pard\intbl Live text\par\pard\intbl\itap2 Inner live\nestcell Marisol Quenby\nestcell{\*\nesttableprops\trowd\cellx3000\cldel\cellx6000\nestrow}\pard\intbl\itap2 Second\nestcell Row live\nestcell{\*\nesttableprops\trowd\cellx3000\cellx6000\nestrow}\pard\intbl\itap1\cell\row\pard\par",
            &["Live text", "Inner live", "Second", "Row live"],
        ),
        // Case 3 of lawkitt/mdoc#1330.
        case(
            r"a footnote in a \cldel cell",
            r"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text{\footnote Live note}\cell Sent{\footnote Marisol Quenby}\cell\row\pard\par",
            both,
        ),
        case(
            r"an endnote in a \cldel cell declared after its text",
            r"\pard\intbl Live text{\footnote\ftnalt Live note}\cell Sent{\footnote\ftnalt Marisol Quenby}\cell{\trowd\cellx3000\cldel\cellx6000\row}\pard\par",
            both,
        ),
        case(
            r"a footnote in a footnote in a \cldel cell",
            r"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text{\footnote Live note}\cell Sent{\footnote See{\footnote Marisol Quenby}}\cell\row\pard\par",
            both,
        ),
        case(
            r"a footnote in a link in a \cldel cell",
            r#"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text{\footnote Live note}\cell {\field{\*\fldinst HYPERLINK "https://example.com"}{\fldrslt Sent{\footnote Marisol Quenby}}}\cell\row\pard\par"#,
            both,
        ),
        case(
            r"a footnote in a code paragraph in a \cldel cell",
            r"{\stylesheet{\s1 Source Code;}}\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text{\footnote Live note}\cell\pard\intbl\s1 Sent{\footnote Marisol Quenby}\cell\row\pard\par",
            both,
        ),
        case(
            r"a footnote alone in an unclosed code paragraph in a \cldel cell",
            r"{\stylesheet{\s1 Source Code;}}\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text{\footnote Live note}\cell\pard\intbl\s1 {\footnote Marisol Quenby}\par\row\pard\par",
            both,
        ),
        case(
            r"a live footnote alone in an unclosed code paragraph, before a \cldel cell",
            r"{\stylesheet{\s1 Source Code;}}\trowd\cellx3000\cellx6000\pard\intbl Live text\cell\pard\intbl\s1 {\footnote Live note}\par\row\trowd\cldel\cellx3000\cellx6000\pard\intbl Marisol Quenby\cell Next\cell\row\pard\par",
            both,
        ),
        case(
            r"a nested table with a footnote in a \cldel cell",
            r"\trowd\cellx3000\cldel\cellx6000\pard\intbl Live text{\footnote Live note}\cell\pard\intbl\itap2 Marisol{\footnote Quenby}\nestcell{\*\nesttableprops\trowd\cellx3000\nestrow}\pard\intbl\itap1\cell\row\pard\par",
            both,
        ),
        case(
            r"an unmarked \clmrg continuation of a \cldel origin, with a footnote",
            r"\trowd\cellx3000\clmgf\cldel\cellx6000\clmrg\cellx9000\pard\intbl Live text{\footnote Live note}\cell Marisol\cell Quenby{\footnote Marisol Quenby}\cell\row\pard\par",
            both,
        ),
        case(
            r"an unmarked \clvmrg continuation of a \cldel origin, with a footnote",
            r"\trowd\cellx3000\clvmgf\cldel\cellx6000\pard\intbl Live text{\footnote Live note}\cell Marisol\cell\row\trowd\cellx3000\clvmrg\cellx6000\pard\intbl Last live\cell Quenby{\footnote Marisol Quenby}\cell\row\pard\par",
            &["Live text", "Live note", "Last live"],
        ),
    ]
}

// ---------------------------------------------------------------------------
// DOC

/// `body` (live text, a live reference, the text up to the deleted
/// reference, that reference) with a live and a deleted note; `refs` and
/// `txt` are the offsets of the reference and text PLCs.
fn doc_with_notes(endnotes: bool) -> Vec<u8> {
    let runs = [
        run("Live text", &[]),
        run("\u{2}", &[]),
        run("Marisol\u{2}", &DELETE),
        run("\r", &[]),
        run("Live note\r", &[]),
        run("Quenby\r", &[]),
    ];
    let cps = |text: &str| text.encode_utf16().count();
    let main = cps("Live text\u{2}Marisol\u{2}\r");
    let (live, gone) = (cps("Live note\r"), cps("Quenby\r"));
    let (count, refs, txt) = if endnotes { (0x60, 0x20A, 0x212) } else { (0x50, 0xAA, 0xB2) };
    with_streams(document(&runs, &[]), |word, table| {
        u32_at(word, 0x4C, main);
        u32_at(word, count, live + gone);
        u32_at(word, refs, table.len());
        u32_at(word, refs + 4, 16);
        for cp in [cps("Live text"), cps("Live text\u{2}Marisol"), main] {
            table.extend_from_slice(&(cp as u32).to_le_bytes());
        }
        table.extend_from_slice(&[1, 0, 1, 0]);
        u32_at(word, txt, table.len());
        u32_at(word, txt + 4, 12);
        for cp in [0, live, live + gone] {
            table.extend_from_slice(&(cp as u32).to_le_bytes());
        }
    })
}

fn doc_cases() -> Vec<Case> {
    let case = |construct, bytes, live| Case { format: Format::Doc, construct, bytes, live };
    let text: &[&str] = &["Live text"];
    let both: &[&str] = &["Live text", "Live note"];
    let cell: &[u8] = &[0x16, 0x24, 1];
    let row: &[u8] = &[0x16, 0x24, 1, 0x17, 0x24, 1];
    vec![
        case(
            "a deleted run",
            document(&[run("Live text", &[]), run("Marisol Quenby", &DELETE), run("\r", &[])], &[]),
            text,
        ),
        case(
            "a deleted paragraph",
            document(&[run("Marisol Quenby\r", &DELETE), run("Live text\r", &[])], &[]),
            text,
        ),
        case(
            "a deleted link",
            document(
                &[
                    run("Live text", &[]),
                    run(
                        "\u{13} HYPERLINK \"mailto:marisol.quenby@example.com\" \u{14}Marisol\u{15}",
                        &DELETE,
                    ),
                    run("\r", &[]),
                ],
                &[],
            ),
            text,
        ),
        case(
            "a deleted cell",
            table_document(
                &[
                    run("Live text\u{7}", &[]),
                    run("Marisol Quenby\u{7}", &DELETE),
                    run("\u{7}", &[]),
                    run("Last live\u{7}", &[]),
                    run("Row live\u{7}", &[]),
                    run("\u{7}", &[]),
                ],
                &[cell, cell, row, cell, cell, row],
            ),
            &["Live text", "Last live", "Row live"],
        ),
        case("a deleted footnote reference", doc_with_notes(false), both),
        case("a deleted endnote reference", doc_with_notes(true), both),
    ]
}

// ---------------------------------------------------------------------------
// ODT

fn odt(body: &str) -> Vec<u8> {
    let content = format!(
        r#"<?xml version="1.0"?><office:document-content
        xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
        xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
        xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
        xmlns:dc="http://purl.org/dc/elements/1.1/"
        xmlns:xlink="http://www.w3.org/1999/xlink">
        <office:body><office:text>{body}</office:text></office:body>
        </office:document-content>"#
    );
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (name, body) in
        [("mimetype", "application/vnd.oasis.opendocument.text"), ("content.xml", content.as_str())]
    {
        zip.start_file(name, options).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn odt_cases() -> Vec<Case> {
    let note = |class: &str, text: &str| {
        format!(
            r#"<text:note text:note-class="{class}"><text:note-citation>1</text:note-citation><text:note-body><text:p>{text}</text:p></text:note-body></text:note>"#
        )
    };
    let case = |construct, deleted: String, body: String, live| {
        let deleted = format!(
            r#"<text:tracked-changes><text:changed-region text:id="c1"><text:deletion><office:change-info><dc:creator>Reviewer</dc:creator></office:change-info>{deleted}</text:deletion></text:changed-region></text:tracked-changes>"#
        );
        Case { format: Format::Odt, construct, bytes: odt(&(deleted + &body)), live }
    };
    let change = r#"<text:change text:change-id="c1"/>"#;
    let text: &[&str] = &["Live text"];
    let both: &[&str] = &["Live text", "Live note"];
    let body = format!("<text:p>Live text{}{change}</text:p>", note("footnote", "Live note"));
    vec![
        case("a deleted run", "<text:p>Marisol Quenby</text:p>".into(), body.clone(), both),
        case(
            "deleted notes",
            format!(
                "<text:p>Marisol{}{}</text:p>",
                note("footnote", "Quenby"),
                note("endnote", "Quenby")
            ),
            body.clone(),
            both,
        ),
        case(
            "a deleted table and list",
            "<table:table><table:table-row><table:table-cell><text:p>Marisol</text:p></table:table-cell></table:table-row></table:table><text:list><text:list-item><text:p>Quenby</text:p></text:list-item></text:list>".into(),
            body,
            both,
        ),
        case(
            "a link whose whole label is deleted",
            "<text:p>Marisol Quenby</text:p>".into(),
            format!(
                r#"<text:p>Live text<text:a xlink:href="mailto:marisol.quenby@example.com">{change}</text:a></text:p>"#
            ),
            text,
        ),
        case(
            "deleted text in a cell",
            "<text:p>Marisol Quenby</text:p>".into(),
            format!(
                "<table:table><table:table-row><table:table-cell><text:p>Live text</text:p></table:table-cell><table:table-cell><text:p>{change}</text:p></table:table-cell></table:table-row></table:table>"
            ),
            text,
        ),
    ]
}
