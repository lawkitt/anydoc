//! OOXML WordprocessingML (.docx / .docm).
//!
//! Resolution pipeline: package parts -> style/numbering models ->
//! spec-order property resolution -> document model.

mod comments;
mod content;
mod deleted;
mod numbering;
mod styles;
mod symbols;

use crate::error::ConvertError;
use crate::model::{Document, Note, NoteKind};
use crate::package::Package;
use crate::package::relationships::{Relationships, read_rels, rel_type, rels_part_for};
use crate::package::xml::{Element, Node, ns};
use crate::shared::assets::AssetSink;
use content::Ctx;
use numbering::Counters;
use std::cell::{Cell, RefCell};

pub fn parse(bytes: &[u8]) -> Result<Document, ConvertError> {
    let pkg = match Package::open(bytes) {
        Ok(p) => p,
        Err(e) => return Err(crate::package::archive::probe_ole(bytes).unwrap_or(e)),
    };
    let pkg = RefCell::new(pkg);

    // OPC part discovery: the main part comes from the package-level
    // officeDocument relationship; its own parts (styles, numbering, notes)
    // from the main part's typed relationships. Conventional paths are the
    // fallback for packages with missing or unusable rels.
    let root_rels = read_rels(&mut pkg.borrow_mut(), "_rels/.rels")?;
    let main_part = root_rels
        .first_of_type(rel_type::OFFICE_DOCUMENT)
        .and_then(|rel| crate::package::path::resolve("", &rel.target).ok())
        .map(|t| t.path)
        .unwrap_or_else(|| "word/document.xml".to_string());
    let doc_rels = read_rels(&mut pkg.borrow_mut(), &rels_part_for(&main_part))?;

    let styles_part = typed_part_path(&doc_rels, &main_part, rel_type::STYLES, "styles.xml");
    let styles_tree = pkg.borrow_mut().optional_xml_part(&styles_part)?;
    let styles =
        styles::Styles::parse_opt(styles_tree.as_ref().and_then(|t| t.find(ns::W, "styles")));

    let numbering_part =
        typed_part_path(&doc_rels, &main_part, rel_type::NUMBERING, "numbering.xml");
    let numbering_tree = pkg.borrow_mut().optional_xml_part(&numbering_part)?;
    let numbering = match numbering_tree.as_ref().and_then(|t| t.find(ns::W, "numbering")) {
        Some(root) => numbering::parse(root, &|style_id| styles.direct_num_id(style_id))?,
        None => Default::default(),
    };

    let mut doc_tree = pkg.borrow_mut().required_xml_part(&main_part)?;
    let mut deletions = deleted::Deletions::default();
    deletions.leave_out_of_document(&mut doc_tree);
    let body = doc_tree
        .find(ns::W, "document")
        .and_then(|d| d.find(ns::W, "body"))
        .ok_or_else(|| ConvertError::malformed_part(main_part.clone(), "no document body"))?;

    let counters = RefCell::new(Counters::default());
    let assets = RefCell::new(AssetSink::new());
    let images = Cell::new(0);
    let hidden = RefCell::new(crate::shared::hidden::HiddenText::default());

    let footnotes_part =
        typed_part_path(&doc_rels, &main_part, rel_type::FOOTNOTES, "footnotes.xml");
    let endnotes_part = typed_part_path(&doc_rels, &main_part, rel_type::ENDNOTES, "endnotes.xml");

    // Comments are read last, so their parts can never take the archive
    // budget from content; their anchors are gathered as the parts that
    // carry them come by.
    let comment_parts = comments::parts(&pkg, &doc_rels, &main_part);
    let mut anchors = comment_parts.as_ref().map(|_| crate::shared::comments::Anchors::default());

    let ctx = Ctx {
        pkg: &pkg,
        rels: doc_rels,
        base_part: main_part,
        styles: &styles,
        numbering: &numbering,
        counters: &counters,
        assets: &assets,
        images: &images,
        hidden: &hidden,
        table_vanish: std::cell::Cell::new(false),
    };
    let blocks = content::parse_blocks(body, &ctx)?;
    if let Some(anchors) = &mut anchors {
        comments::walk_text(body, anchors);
    }

    let mut note_parts = Vec::new();
    for (part, root_name, elem_name, prefix, kind) in [
        (footnotes_part, "footnotes", "footnote", "fn", NoteKind::Footnote),
        (endnotes_part, "endnotes", "endnote", "en", NoteKind::Endnote),
    ] {
        let Some(mut tree) = pkg.borrow_mut().optional_xml_part(&part)? else {
            continue;
        };
        for root in tree.children.iter_mut().filter_map(Node::as_elem_mut) {
            for note in root.children.iter_mut().filter_map(Node::as_elem_mut) {
                if let Some(id) = note_id(note, elem_name, prefix) {
                    deletions.leave_out_of_note(id, note);
                }
            }
        }
        note_parts.push((part, tree, root_name, elem_name, prefix, kind));
    }
    let deleted_notes = deletions.notes();
    let mut notes = Vec::new();
    for (part, tree, root_name, elem_name, prefix, kind) in note_parts {
        let Some(root) = tree.find(ns::W, root_name) else {
            continue;
        };
        if let Some(anchors) = &mut anchors {
            comments::walk_text(root, anchors);
        }
        let note_rels = read_rels(&mut pkg.borrow_mut(), &rels_part_for(&part))?;
        let note_ctx = ctx.for_part(note_rels, part);
        for note in root.find_all(ns::W, elem_name) {
            if matches!(
                note.attr(ns::W, "type"),
                Some("separator") | Some("continuationSeparator") | Some("continuationNotice")
            ) {
                continue;
            }
            let Some(id) = note_id(note, elem_name, prefix) else { continue };
            if deleted_notes.contains(&id) {
                continue;
            }
            notes.push(Note { id, kind, blocks: content::parse_blocks(note, &note_ctx)? });
        }
    }

    let assets = std::mem::take(&mut assets.borrow_mut().assets);
    let hidden_text_left_out = hidden.borrow().count();
    let (comments, comments_not_extracted) = match (comment_parts, anchors) {
        (Some(parts), Some(anchors)) => comments::read(&pkg, &parts, anchors.finish()),
        _ => (Vec::new(), 0),
    };
    Ok(Document {
        blocks,
        notes,
        assets,
        source_images: Some(images.get()),
        hidden_text_left_out,
        hidden_sheet_content: Default::default(),
        comments,
        comments_not_extracted,
    })
}

/// The id a note's references carry in the model (`fn<id>`, `en<id>`).
fn note_id(elem: &Element, elem_name: &str, prefix: &str) -> Option<String> {
    let id = elem.is(ns::W, elem_name).then(|| elem.attr(ns::W, "id"))??;
    Some(format!("{prefix}{id}"))
}

/// Path of a typed related part, resolved against the main part; falls back
/// to the conventional sibling name when the relationship is absent.
fn typed_part_path(rels: &Relationships, base: &str, rel_type: &str, fallback: &str) -> String {
    let reference = rels.first_of_type(rel_type).map(|rel| rel.target.as_str()).unwrap_or(fallback);
    match crate::package::path::resolve(base, reference) {
        Ok(target) => target.path,
        Err(e) => {
            log::warn!("skipping unresolvable related-part target {reference:?}: {e}");
            crate::package::path::resolve(base, fallback)
                .map(|t| t.path)
                .unwrap_or_else(|_| fallback.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, ImageSource, Inline};
    use std::io::{Cursor, Write};

    fn docx_parts(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        for (name, body) in parts {
            w.start_file(*name, opts).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn docx(document: &str, rels: &str) -> Vec<u8> {
        docx_parts(&[("word/document.xml", document), ("word/_rels/document.xml.rels", rels)])
    }

    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    #[test]
    fn ruby_phonetic_guide_keeps_its_base_text() {
        // A w:ruby (run content) keeps its base text and leaves out the
        // pronunciation (w:rt); without a ruby branch the whole guide was
        // dropped. A base's deleted run stays out and an inserted one in.
        let body = r#"<w:p>
            <w:r><w:t xml:space="preserve">Before </w:t></w:r>
            <w:r><w:ruby>
                <w:rubyPr><w:rubyAlign w:val="center"/></w:rubyPr>
                <w:rt><w:r><w:t>t&#333;</w:t></w:r></w:rt>
                <w:rubyBase><w:r><w:t>&#26481;</w:t></w:r>
                    <w:del w:id="1" w:author="a"><w:r><w:delText>x</w:delText></w:r></w:del>
                    <w:ins w:id="2" w:author="a"><w:r><w:rPr><w:b/></w:rPr><w:t>&#20140;</w:t></w:r></w:ins>
                </w:rubyBase>
            </w:ruby></w:r>
            <w:r><w:t xml:space="preserve"> after</w:t></w:r>
        </w:p>"#;
        let document = format!(r#"<w:document {W}><w:body>{body}</w:body></w:document>"#);
        let bytes = docx_parts(&[("word/document.xml", &document)]);
        let markdown = crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap();
        assert_eq!(markdown, "Before 東**京** after\n");
    }

    #[test]
    fn ole_preview_comes_from_the_processed_markup_branch() {
        // Both branches of an mc:AlternateContent hold a shape with the
        // object's ShapeID; the choice requires an unsupported namespace,
        // so the fallback's preview is the one rendered and retained.
        let document = format!(
            r#"<w:document {W}
                xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office"
                xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
                xmlns:x="urn:example:unsupported"><w:body><w:p><w:r><w:object>
                <mc:AlternateContent>
                    <mc:Choice Requires="x"><v:shape id="_x0000_i1025"><v:imagedata r:id="rIdChoice"/></v:shape></mc:Choice>
                    <mc:Fallback><v:shape id="_x0000_i1025"><v:imagedata r:id="rIdFallback"/></v:shape></mc:Fallback>
                </mc:AlternateContent>
                <o:OLEObject ProgID="Excel.Sheet.12" ShapeID="_x0000_i1025" r:id="rIdOle"/>
            </w:object></w:r></w:p></w:body></w:document>"#
        );
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rIdChoice" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/choice.png"/>
            <Relationship Id="rIdFallback" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fallback.png"/>
            <Relationship Id="rIdOle" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject" Target="embeddings/oleObject1.bin"/>
        </Relationships>"#;
        let bytes = docx_parts(&[
            ("word/document.xml", &document),
            ("word/_rels/document.xml.rels", rels),
            ("word/media/choice.png", "choice"),
            ("word/media/fallback.png", "fallback"),
            ("word/embeddings/oleObject1.bin", "ole"),
        ]);
        let doc = parse(&bytes).unwrap();
        let parts: Vec<&str> = doc.assets.iter().map(|a| a.origin_part.as_str()).collect();
        assert_eq!(parts, ["word/embeddings/oleObject1.bin", "word/media/fallback.png"]);
        let Block::Paragraph(inlines) = &doc.blocks[0] else { panic!("{:?}", doc.blocks) };
        assert!(matches!(
            &inlines[..],
            [Inline::Image { source: ImageSource::Asset(id), .. }] if *id == doc.assets[1].id
        ));
        assert_eq!(doc.source_images, Some(1));
    }

    #[test]
    fn nested_markup_branches_pick_the_processed_picture() {
        // An unsupported choice is never searched for a picture: not inside
        // the object's preview shape, and not after the object it holds was
        // skipped (the fallback's ordinary picture renders instead).
        let ns = r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office"
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
            xmlns:x="urn:example:unsupported""#;
        let in_shape = r#"<w:object><v:shape id="_x0000_i1025"><mc:AlternateContent>
                <mc:Choice Requires="x"><v:imagedata r:id="rIdChoice"/></mc:Choice>
                <mc:Fallback><v:imagedata r:id="rIdFallback"/></mc:Fallback>
            </mc:AlternateContent></v:shape>
            <o:OLEObject ProgID="Excel.Sheet.12" ShapeID="_x0000_i1025" r:id="rIdOle"/></w:object>"#;
        let object_skipped = r#"<w:pict><mc:AlternateContent>
                <mc:Choice Requires="x"><v:shape id="_x0000_i1025"><v:imagedata r:id="rIdChoice"/></v:shape>
                    <o:OLEObject ProgID="Excel.Sheet.12" ShapeID="_x0000_i1025" r:id="rIdOle"/></mc:Choice>
                <mc:Fallback><v:shape id="_x0000_i1026"><v:imagedata r:id="rIdFallback"/></v:shape></mc:Fallback>
            </mc:AlternateContent></w:pict>"#;
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rIdChoice" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/choice.png"/>
            <Relationship Id="rIdFallback" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fallback.png"/>
            <Relationship Id="rIdOle" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject" Target="embeddings/oleObject1.bin"/>
        </Relationships>"#;
        for (drawing, retained) in [
            (in_shape, &["word/embeddings/oleObject1.bin", "word/media/fallback.png"][..]),
            (object_skipped, &["word/media/fallback.png"][..]),
        ] {
            let document = format!(
                r#"<w:document {W} {ns}><w:body><w:p><w:r>{drawing}</w:r></w:p></w:body></w:document>"#
            );
            let bytes = docx_parts(&[
                ("word/document.xml", &document),
                ("word/_rels/document.xml.rels", rels),
                ("word/media/choice.png", "choice"),
                ("word/media/fallback.png", "fallback"),
                ("word/embeddings/oleObject1.bin", "ole"),
            ]);
            let doc = parse(&bytes).unwrap();
            let parts: Vec<&str> = doc.assets.iter().map(|a| a.origin_part.as_str()).collect();
            assert_eq!(parts, retained, "{drawing}");
            let fallback = doc.assets.last().unwrap().id;
            let Block::Paragraph(inlines) = &doc.blocks[0] else { panic!("{:?}", doc.blocks) };
            assert!(
                matches!(
                    &inlines[..],
                    [Inline::Image { source: ImageSource::Asset(id), .. }] if *id == fallback
                ),
                "{drawing}: {inlines:?}"
            );
            assert_eq!(doc.source_images, Some(1), "{drawing}");
        }
    }

    #[test]
    fn hidden_ruby_hides_a_base_that_does_not_show_itself() {
        // The ruby's run is hidden (w:vanish): a base run without its own
        // properties stays hidden and is counted; one that sets vanish off
        // shows, and bold over the run carries into the base.
        let body = r#"<w:p>
            <w:r><w:t xml:space="preserve">Before </w:t></w:r>
            <w:r><w:rPr><w:b/><w:vanish/></w:rPr><w:ruby>
                <w:rt><w:r><w:t>t&#333;</w:t></w:r></w:rt>
                <w:rubyBase><w:r><w:t>&#26481;</w:t></w:r>
                    <w:r><w:rPr><w:vanish w:val="0"/></w:rPr><w:t>&#20140;</w:t></w:r>
                </w:rubyBase>
            </w:ruby></w:r>
            <w:r><w:t xml:space="preserve"> after</w:t></w:r>
        </w:p>"#;
        let document = format!(r#"<w:document {W}><w:body>{body}</w:body></w:document>"#);
        let bytes = docx_parts(&[("word/document.xml", &document)]);
        let doc = parse(&bytes).unwrap();
        assert_eq!(crate::render::markdown::document_to_markdown(&doc), "Before **京** after\n");
        assert_eq!(doc.hidden_text_left_out, 1);
    }

    #[test]
    fn bare_less_than_returns_an_error_instead_of_truncated_markdown() {
        for paragraph in [
            "Pump A < pump B in flow rate.",
            "< First paragraph.",
            "Pump A </ pump B in flow rate.",
        ] {
            let document = format!(
                r#"<w:document {W}><w:body>
                <w:p><w:r><w:t>Before.</w:t></w:r></w:p>
                <w:p><w:r><w:t>{paragraph}</w:t></w:r></w:p>
                <w:p><w:r><w:t>After.</w:t></w:r></w:p>
                </w:body></w:document>"#
            );
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            assert!(matches!(
                crate::to_markdown_bytes(&bytes, crate::Format::Docx),
                Err(ConvertError::Malformed { .. })
            ));
        }
    }

    #[test]
    fn escaped_less_than_keeps_later_paragraphs() {
        let document = format!(
            r#"<w:document {W}><w:body>
            <w:p><w:r><w:t>Pump A &lt; pump B.</w:t></w:r></w:p>
            <w:p><w:r><w:t>After.</w:t></w:r></w:p>
            </w:body></w:document>"#
        );
        let bytes = docx_parts(&[("word/document.xml", &document)]);
        assert_eq!(
            crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap(),
            "Pump A < pump B.\n\nAfter.\n"
        );
    }

    fn find_image(blocks: &[Block]) -> Option<&Inline> {
        blocks.iter().find_map(|b| match b {
            Block::Paragraph(inlines) => inlines.iter().find(|i| matches!(i, Inline::Image { .. })),
            _ => None,
        })
    }

    #[test]
    fn linked_image_relationship_becomes_an_external_source() {
        // M9: `r:link` with an external-mode relationship must carry the URL
        // instead of failing the internal-part loader.
        let document = r#"<w:document
            xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
            <w:body><w:p><w:r><w:drawing>
                <a:blip r:link="rId9"/>
            </w:drawing></w:r></w:p></w:body></w:document>"#;
        let rels = r#"<Relationships
            xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rId9"
                Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image"
                Target="https://e.com/pic.png" TargetMode="External"/>
            </Relationships>"#;
        let doc = parse(&docx(document, rels)).unwrap();
        let image = find_image(&doc.blocks).expect("image inline");
        let Inline::Image { source, .. } = image else { unreachable!() };
        assert_eq!(*source, ImageSource::External("https://e.com/pic.png".into()));
        assert!(doc.assets.is_empty(), "external images are not retained as assets");
    }

    fn numbering_with_start(start: &str) -> String {
        format!(
            r#"<w:numbering {W}>
            <w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0">
                <w:numFmt w:val="decimal"/><w:start w:val="{start}"/>
            </w:lvl></w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
            </w:numbering>"#
        )
    }

    fn numbered_paragraphs() -> String {
        let para = r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
            <w:r><w:t>item</w:t></w:r></w:p>"#;
        format!(r#"<w:document {W}><w:body>{para}{para}</w:body></w:document>"#)
    }

    #[test]
    fn instances_sharing_an_abstract_continue_one_sequence() {
        // #96: Word treats every w:num that references one w:abstractNum as
        // the same logical list; converters emit exactly this shape for a
        // single outline split across several numIds. Counters must continue
        // across the instance switches, and a startOverride must restart.
        let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>one</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>two</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>three</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="3"/></w:numPr></w:pPr><w:r><w:t>ten</w:t></w:r></w:p>
            </w:body></w:document>"#;
        let numbering = r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:abstractNum w:abstractNumId="7">
                <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:start w:val="1"/></w:lvl>
            </w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="7"/></w:num>
            <w:num w:numId="2"><w:abstractNumId w:val="7"/></w:num>
            <w:num w:numId="3"><w:abstractNumId w:val="7"/>
                <w:lvlOverride w:ilvl="0"><w:startOverride w:val="10"/></w:lvlOverride>
            </w:num>
            </w:numbering>"#;
        let bytes =
            docx_parts(&[("word/document.xml", document), ("word/numbering.xml", numbering)]);
        let doc = parse(&bytes).unwrap();
        let starts: Vec<u64> = doc
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::List(list) if list.ordered() => Some(list.start),
                _ => None,
            })
            .collect();
        assert_eq!(
            starts,
            [1, 3, 10],
            "instance 2 continues at three; the override restarts at ten"
        );
    }

    #[test]
    fn returning_to_an_overriding_instance_continues_its_count() {
        // A startOverride applies once per instance: A(0) -> B(1) -> A(0)
        // numbers the outer items 1, 2, not 1, 1 (Codex review of the #129
        // port).
        let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>outer one</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>inner</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>outer two</w:t></w:r></w:p>
            </w:body></w:document>"#;
        let numbering = r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:abstractNum w:abstractNumId="0">
                <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:start w:val="5"/><w:lvlText w:val="%1."/></w:lvl>
                <w:lvl w:ilvl="1"><w:numFmt w:val="lowerLetter"/><w:start w:val="1"/><w:lvlText w:val="%2)"/></w:lvl>
            </w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/>
                <w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride>
            </w:num>
            <w:num w:numId="2"><w:abstractNumId w:val="0"/></w:num>
            </w:numbering>"#;
        let bytes =
            docx_parts(&[("word/document.xml", document), ("word/numbering.xml", numbering)]);
        let md = crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap();
        assert!(md.contains("1. outer one"), "{md}");
        assert!(md.contains("2. outer two"), "{md}");
        assert!(!md.contains("1. outer two"), "{md}");
    }

    #[test]
    fn a_composite_label_reads_an_unused_ancestor_override() {
        // A numbers level 0 from 3; B overrides level 0 to start at 10 and
        // enters at level 1 with `%1.%2`. Its label reads B's override for
        // the ancestor (10.1), as it did when counters were per numId, not
        // A's running value (3.1).
        let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>outer</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>inner</w:t></w:r></w:p>
            </w:body></w:document>"#;
        let numbering = r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:abstractNum w:abstractNumId="0">
                <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:start w:val="3"/><w:lvlText w:val="%1."/></w:lvl>
                <w:lvl w:ilvl="1"><w:numFmt w:val="decimal"/><w:start w:val="1"/><w:lvlText w:val="%1.%2"/></w:lvl>
            </w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
            <w:num w:numId="2"><w:abstractNumId w:val="0"/>
                <w:lvlOverride w:ilvl="0"><w:startOverride w:val="10"/></w:lvlOverride>
            </w:num>
            </w:numbering>"#;
        let bytes =
            docx_parts(&[("word/document.xml", document), ("word/numbering.xml", numbering)]);
        let md = crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap();
        assert!(md.contains("10.1 inner"), "{md}");
        assert!(!md.contains("3.1 inner"), "{md}");
    }

    #[test]
    fn override_restart_does_not_leak_into_the_next_instance() {
        // Entering an overriding instance schedules ITS levels' restarts; a
        // following plain instance of the same abstract must keep counting
        // instead of consuming a restart it never earned. Also exercises a
        // numId that would collide with a u64::MAX sentinel if one existed.
        let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="18446744073709551615"/></w:numPr></w:pPr><w:r><w:t>one</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>sub</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="3"/></w:numPr></w:pPr><w:r><w:t>two</w:t></w:r></w:p>
            </w:body></w:document>"#;
        let numbering = r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:abstractNum w:abstractNumId="0">
                <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:start w:val="1"/></w:lvl>
                <w:lvl w:ilvl="1"><w:numFmt w:val="lowerLetter"/><w:start w:val="1"/></w:lvl>
            </w:abstractNum>
            <w:num w:numId="18446744073709551615"><w:abstractNumId w:val="0"/></w:num>
            <w:num w:numId="2"><w:abstractNumId w:val="0"/>
                <w:lvlOverride w:ilvl="0"><w:startOverride w:val="10"/></w:lvlOverride>
            </w:num>
            <w:num w:numId="3"><w:abstractNumId w:val="0"/></w:num>
            </w:numbering>"#;
        let bytes =
            docx_parts(&[("word/document.xml", document), ("word/numbering.xml", numbering)]);
        let doc = parse(&bytes).unwrap();
        let mut starts: Vec<Option<u64>> = Vec::new();
        fn walk_lists(blocks: &[Block], out: &mut Vec<Option<u64>>) {
            for b in blocks {
                if let Block::List(list) = b {
                    out.push(list.ordered().then_some(list.start));
                    for item in &list.items {
                        walk_lists(&item.blocks, out);
                    }
                }
            }
        }
        walk_lists(&doc.blocks, &mut starts);
        assert_eq!(
            starts,
            [Some(1), Some(1), Some(2)],
            "sub-list starts at a; the outer sequence continues at two across              the overriding instance instead of restarting"
        );
    }

    #[test]
    fn huge_numbering_start_values_cannot_overflow() {
        // H2: w:start is ST_DecimalNumber (xsd:int); out-of-range values are
        // clamped so document-order increments can never overflow.
        for start in ["18446744073709551615", "-5", "2147483647"] {
            let bytes = docx_parts(&[
                ("word/document.xml", &numbered_paragraphs()),
                ("word/numbering.xml", &numbering_with_start(start)),
            ]);
            let doc = parse(&bytes).expect(start);
            assert!(!doc.blocks.is_empty());
        }
    }

    #[test]
    fn partial_num_pr_inherits_property_by_property() {
        // M1: a direct numPr carrying only ilvl merges with the style's
        // numId instead of suppressing numbering.
        let document = format!(
            r#"<w:document {W}><w:body>
            <w:p><w:pPr><w:pStyle w:val="Listy"/>
                <w:numPr><w:ilvl w:val="1"/></w:numPr></w:pPr>
                <w:r><w:t>second level</w:t></w:r></w:p>
            </w:body></w:document>"#
        );
        let styles = format!(
            r#"<w:styles {W}>
            <w:style w:type="paragraph" w:styleId="Listy">
                <w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr>
            </w:style></w:styles>"#
        );
        let numbering = format!(
            r#"<w:numbering {W}>
            <w:abstractNum w:abstractNumId="0">
                <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:start w:val="1"/></w:lvl>
                <w:lvl w:ilvl="1"><w:numFmt w:val="lowerLetter"/><w:start w:val="1"/></w:lvl>
            </w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
            </w:numbering>"#
        );
        let bytes = docx_parts(&[
            ("word/document.xml", &document),
            ("word/styles.xml", &styles),
            ("word/numbering.xml", &numbering),
        ]);
        let doc = parse(&bytes).unwrap();
        let Some(Block::List(list)) = doc.blocks.first() else {
            panic!("expected a list, got {:?}", doc.blocks.first());
        };
        assert_eq!(
            list.marker,
            crate::model::MarkerKind::LowerAlpha,
            "level 1 of the style's numbering"
        );
    }

    #[test]
    fn symbol_checkboxes_preserve_states_and_run_style() {
        for (font, empty, checked) in [
            ("Wingdings 2", "00A3", "0052"),
            ("wingdings 2", "F0A3", "F052"),
            ("Wingdings", "006F", "00FE"),
            ("WINGDINGS", "F06F", "F0FE"),
        ] {
            let document = format!(
                r#"<w:document {W}><w:body><w:p>
                <w:r><w:rPr><w:b/></w:rPr><w:sym w:font="{font}" w:char="{checked}"/><w:t> yes</w:t></w:r>
                <w:r><w:t xml:space="preserve"> </w:t><w:sym w:font="{font}" w:char="{empty}"/><w:t> no ☑</w:t></w:r>
                </w:p></w:body></w:document>"#
            );
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            let doc = parse(&bytes).unwrap();
            let Some(Block::Paragraph(inlines)) = doc.blocks.first() else { panic!() };
            assert_eq!(crate::model::inlines_to_plain_text(inlines), "☑ yes □ no ☑");
            assert_eq!(
                crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap().trim(),
                "**☑ yes** □ no ☑"
            );
        }
    }

    #[test]
    fn symbol_checkboxes_in_table_keep_unselected_option_separate() {
        let document = format!(
            r#"<w:document {W}><w:body><w:tbl><w:tr><w:tc>
            <w:p><w:r><w:t>☑ Required, amount:</w:t></w:r></w:p>
            <w:p><w:r><w:sym w:font="Wingdings 2" w:char="00A3"/><w:t>Not required</w:t></w:r></w:p>
            </w:tc></w:tr></w:tbl></w:body></w:document>"#
        );
        let bytes = docx_parts(&[("word/document.xml", &document)]);
        let markdown = crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap();
        assert!(markdown.contains("☑ Required, amount:<br>□Not required"), "{markdown}");
    }

    #[test]
    fn unknown_or_malformed_symbols_do_not_invent_checkbox_states() {
        for attrs in [
            r#"w:font="Arial" w:char="0052""#,
            r#"w:font="Wingdings 2" w:char="0001""#,
            r#"w:font="Wingdings 2" w:char="not-hex""#,
            r#"w:font="Wingdings 2" w:char="+00A3""#,
            r#"w:font="Wingdings 2" w:char="000A3""#,
            r#"w:font="Wingdings 2" w:char="""#,
            r#"w:font="Wingdings 2" w:char="100A3""#,
            r#"w:font="Wingdings 2""#,
            r#"w:char="00A3""#,
        ] {
            let document = format!(
                r#"<w:document {W}><w:body><w:p><w:r>
                <w:t>before</w:t><w:sym {attrs}/><w:t>after</w:t>
                </w:r></w:p></w:body></w:document>"#
            );
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            assert_eq!(
                crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap().trim(),
                "beforeafter"
            );
        }
    }

    #[test]
    fn symbol_glyphs_load_from_the_font_code_page() {
        // Word's legacy round bullet is Symbol F0B7 (#193); Wingdings'
        // bullet squares and arrowheads, and Symbol's operators, come from
        // the same code-page tables. Both the byte form and the U+F000..F0FF
        // form must load, and the font name is case-insensitive.
        for (font, form, expected) in [
            ("Symbol", "F0B7", "\u{2022}"),
            ("Symbol", "00B7", "\u{2022}"),
            ("symbol", "f0b7", "\u{2022}"),
            ("Wingdings", "F0A7", "\u{25aa}"),
            ("WINGDINGS", "00A7", "\u{25aa}"),
            ("Wingdings", "F0D8", "\u{27a2}"),
            ("Wingdings", "F0B7", "\u{1f550}"),
            ("Symbol", "F0A3", "\u{2264}"),
            ("Symbol", "F0B3", "\u{2265}"),
            ("Symbol", "F0BA", "\u{2261}"),
            ("Symbol", "F0BB", "\u{2248}"),
        ] {
            let document = format!(
                r#"<w:document {W}><w:body><w:p><w:r>
                <w:t>before </w:t><w:sym w:font="{font}" w:char="{form}"/><w:t> after</w:t>
                </w:r></w:p></w:body></w:document>"#
            );
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            let doc = parse(&bytes).unwrap();
            let Some(Block::Paragraph(inlines)) = doc.blocks.first() else { panic!() };
            assert_eq!(
                crate::model::inlines_to_plain_text(inlines),
                format!("before {expected} after"),
            );
        }
    }

    #[test]
    fn symbol_glyphs_accept_a_unicode_valued_w_char() {
        // Converters that store the character itself in w:char keep working
        // for the symbol fonts (#193's Symbol operators). A value too large
        // to be a font code is the character; private-use values never load.
        for (form, expected) in [("2264", "\u{2264}"), ("2248", "\u{2248}")] {
            let document = format!(
                r#"<w:document {W}><w:body><w:p><w:r>
                <w:t>p </w:t><w:sym w:font="Symbol" w:char="{form}"/><w:t> q</w:t>
                </w:r></w:p></w:body></w:document>"#
            );
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            let doc = parse(&bytes).unwrap();
            let Some(Block::Paragraph(inlines)) = doc.blocks.first() else { panic!() };
            assert_eq!(crate::model::inlines_to_plain_text(inlines), format!("p {expected} q"));
        }
        for font in ["Wingdings", "Symbol"] {
            let document = format!(
                r#"<w:document {W}><w:body><w:p><w:r>
                <w:t>before</w:t><w:sym w:font="{font}" w:char="E06F"/><w:t>after</w:t>
                </w:r></w:p></w:body></w:document>"#
            );
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            let doc = parse(&bytes).unwrap();
            let Some(Block::Paragraph(inlines)) = doc.blocks.first() else { panic!() };
            assert_eq!(crate::model::inlines_to_plain_text(inlines), "beforeafter");
        }
    }

    #[test]
    fn unknown_or_malformed_symbol_glyphs_stay_dropped() {
        for attrs in [
            r#"w:font="Arial" w:char="2013""#,
            r#"w:font="Wingdings" w:char="0010""#,
            r#"w:font="Wingdings" w:char="not-hex""#,
            r#"w:font="Wingdings" w:char="+00A7""#,
            r#"w:font="Wingdings" w:char="""#,
            r#"w:font="Wingdings" w:char="100A7""#,
            r#"w:font="Wingdings""#,
            r#"w:char="F0A7""#,
        ] {
            let document = format!(
                r#"<w:document {W}><w:body><w:p><w:r>
                <w:t>before</w:t><w:sym {attrs}/><w:t>after</w:t>
                </w:r></w:p></w:body></w:document>"#
            );
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            assert_eq!(
                crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap().trim(),
                "beforeafter",
                "attrs: {attrs}",
            );
        }
    }

    #[test]
    fn unmarked_run_edge_whitespace_is_kept() {
        // Converters that never write xml:space carry inter-word spacing on
        // run edges; dropping it glues the words together.
        let document = format!(
            r#"<w:document {W}><w:body><w:p>
            <w:r><w:t>This</w:t></w:r>
            <w:r><w:t> by-law</w:t></w:r>
            <w:r><w:t> grants</w:t></w:r>
            </w:p></w:body></w:document>"#
        );
        let doc = parse(&docx_parts(&[("word/document.xml", &document)])).unwrap();
        let Some(Block::Paragraph(inlines)) = doc.blocks.first() else { panic!() };
        assert_eq!(crate::model::inlines_to_plain_text(inlines), "This by-law grants");
    }

    #[test]
    fn page_break_between_runs_keeps_the_word_boundary() {
        // A w:br is unrepresentable in Markdown whatever its type, but the
        // runs it separates must not merge into a word the document never
        // had. A break ending a paragraph still leaves no stray marker.
        let cases = [
            (
                r#"<w:p><w:r><w:t>Alfa</w:t><w:br w:type="page"/><w:t>Beta</w:t></w:r></w:p>"#,
                "Alfa\\\nBeta\n",
            ),
            (
                r#"<w:p><w:r><w:t>Alfa</w:t><w:br w:type="page"/></w:r></w:p>
                <w:p><w:r><w:t>Beta</w:t></w:r></w:p>"#,
                "Alfa\n\nBeta\n",
            ),
        ];
        for (body, expected) in cases {
            let document = format!(r#"<w:document {W}><w:body>{body}</w:body></w:document>"#);
            let bytes = docx_parts(&[("word/document.xml", &document)]);
            let markdown = crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap();
            assert_eq!(markdown, expected, "body: {body}");
        }
    }

    #[test]
    fn non_breaking_hyphen_renders_as_a_hyphen() {
        // Word writes a non-breaking hyphen as its own run element; dropping
        // it joins the text on either side.
        let document = format!(
            r#"<w:document {W}><w:body><w:p><w:r><w:t>Call 555</w:t><w:noBreakHyphen/><w:t>0123 by e</w:t><w:noBreakHyphen/><w:t>mail</w:t></w:r></w:p></w:body></w:document>"#
        );
        let bytes = docx_parts(&[("word/document.xml", &document)]);
        let markdown = crate::to_markdown_bytes(&bytes, crate::Format::Docx).unwrap();
        assert_eq!(markdown, "Call 555-0123 by e-mail\n");
    }

    #[test]
    fn numbered_heading_keeps_its_number() {
        // H1: a heading style with numbering shows its label and advances
        // the sequence.
        let document = format!(
            r#"<w:document {W}><w:body>
            <w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Intro</w:t></w:r></w:p>
            <w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:r><w:t>Details</w:t></w:r></w:p>
            </w:body></w:document>"#
        );
        let styles = format!(
            r#"<w:styles {W}>
            <w:style w:type="paragraph" w:styleId="H1"><w:name w:val="heading 1"/>
                <w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr>
            </w:style></w:styles>"#
        );
        let numbering = format!(
            r#"<w:numbering {W}>
            <w:abstractNum w:abstractNumId="0">
                <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:start w:val="1"/>
                    <w:lvlText w:val="%1."/><w:pStyle w:val="H1"/></w:lvl>
            </w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
            </w:numbering>"#
        );
        let bytes = docx_parts(&[
            ("word/document.xml", &document),
            ("word/styles.xml", &styles),
            ("word/numbering.xml", &numbering),
        ]);
        let doc = parse(&bytes).unwrap();
        let headings: Vec<String> = doc
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Heading { content, .. } => {
                    Some(crate::model::inlines_to_plain_text(content))
                }
                _ => None,
            })
            .collect();
        assert_eq!(headings, vec!["1. Intro", "2. Details"]);
    }
}
