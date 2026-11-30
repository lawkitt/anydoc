//! Synthetic Word 97 documents: no private or application-generated fixtures.

use std::io::{Cursor, Read, Write};

pub const DELETE: [u8; 3] = [0x00, 0x08, 1];

pub struct Run<'a> {
    pub text: &'a str,
    pub chpx: &'a [u8],
    pub prm: u16,
}

pub fn run<'a>(text: &'a str, chpx: &'a [u8]) -> Run<'a> {
    Run { text, chpx, prm: 0 }
}

pub fn u16_at(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

pub fn u32_at(bytes: &mut [u8], offset: usize, value: usize) {
    bytes[offset..offset + 4].copy_from_slice(&(value as u32).to_le_bytes());
}

/// One UTF-16 piece and CHPX run per segment. All offsets in FKPs are file
/// positions; the piece-table boundaries count UTF-16 code units instead.
pub fn document(runs: &[Run<'_>], prcs: &[&[u8]]) -> Vec<u8> {
    let mut word = vec![0; 2048];
    u16_at(&mut word, 0, 0xA5EC);
    u16_at(&mut word, 2, 0xC1);
    u16_at(&mut word, 6, 0x0409);
    u16_at(&mut word, 0x0A, 4); // fComplex
    u16_at(&mut word, 0x20, 14); // csw
    u16_at(&mut word, 0x3E, 22); // cslw
    u16_at(&mut word, 0x98, 93); // cbRgFcLcb
    let n = runs.len();
    let mut plc = vec![0; 4 + n * 12];
    let mut fkp = vec![0; 512];
    let mut blob = ((n + 1) * 4 + n + 1) & !1;
    let mut cp = 0;
    let mut fc = 1024;
    for (i, run) in runs.iter().enumerate() {
        u32_at(&mut plc, i * 4, cp);
        u32_at(&mut plc, (n + 1) * 4 + i * 8 + 2, fc);
        u16_at(&mut plc, (n + 1) * 4 + i * 8 + 6, run.prm);
        u32_at(&mut fkp, i * 4, fc);
        if !run.chpx.is_empty() {
            fkp[(n + 1) * 4 + i] = (blob / 2) as u8;
            fkp[blob] = run.chpx.len() as u8;
            fkp[blob + 1..blob + 1 + run.chpx.len()].copy_from_slice(run.chpx);
            blob = (blob + run.chpx.len() + 2) & !1;
        }
        for unit in run.text.encode_utf16() {
            u16_at(&mut word, fc, unit);
            fc += 2;
            cp += 1;
        }
    }
    assert!(fc <= 1536 && blob < 511);
    u32_at(&mut plc, n * 4, cp);
    u32_at(&mut fkp, n * 4, fc);
    fkp[511] = n as u8;
    word[1536..2048].copy_from_slice(&fkp);
    u32_at(&mut word, 0x18, 1024);
    u32_at(&mut word, 0x1C, fc);
    u32_at(&mut word, 0x4C, cp);
    let mut table = Vec::new();
    for prc in prcs {
        table.push(1);
        table.extend_from_slice(&(prc.len() as u16).to_le_bytes());
        table.extend_from_slice(prc);
    }
    table.push(2);
    table.extend_from_slice(&(plc.len() as u32).to_le_bytes());
    table.extend_from_slice(&plc);
    u32_at(&mut word, 0x1A2, 0);
    u32_at(&mut word, 0x1A6, table.len());
    u32_at(&mut word, 0xFA, table.len());
    u32_at(&mut word, 0xFE, 12);
    for value in [1024u32, fc as u32, 3] {
        table.extend_from_slice(&value.to_le_bytes());
    }
    let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    ole.create_stream("WordDocument").unwrap().write_all(&word).unwrap();
    ole.create_stream("0Table").unwrap().write_all(&table).unwrap();
    ole.into_inner().into_inner()
}

pub fn with_streams(bytes: Vec<u8>, edit: impl FnOnce(&mut Vec<u8>, &mut Vec<u8>)) -> Vec<u8> {
    let mut ole = cfb::CompoundFile::open(Cursor::new(bytes)).unwrap();
    let mut word = Vec::new();
    let mut table = Vec::new();
    ole.open_stream("WordDocument").unwrap().read_to_end(&mut word).unwrap();
    ole.open_stream("0Table").unwrap().read_to_end(&mut table).unwrap();
    edit(&mut word, &mut table);
    ole.create_stream("WordDocument").unwrap().write_all(&word).unwrap();
    ole.create_stream("0Table").unwrap().write_all(&table).unwrap();
    ole.into_inner().into_inner()
}

/// PAPX entries use the same segment boundaries as the character runs.
pub fn table_document(runs: &[Run<'_>], properties: &[&[u8]]) -> Vec<u8> {
    with_streams(document(runs, &[]), |word, table| {
        let n = runs.len();
        let mut page = vec![0; 512];
        let mut blob = ((n + 1) * 4 + n * 13 + 1) & !1;
        let mut fc = 1024;
        for (i, (run, props)) in runs.iter().zip(properties).enumerate() {
            u32_at(&mut page, i * 4, fc);
            fc += run.text.encode_utf16().count() * 2;
            page[(n + 1) * 4 + i * 13] = (blob / 2) as u8;
            // cb == 0 form, padded UPX containing istd followed by grpprl.
            let len = (2 + props.len() + 1) & !1;
            page[blob + 1] = (len / 2) as u8;
            page[blob + 4..blob + 4 + props.len()].copy_from_slice(props);
            blob += 2 + len;
        }
        assert!(blob < 511);
        u32_at(&mut page, n * 4, fc);
        page[511] = n as u8;
        u32_at(word, 0x102, table.len());
        u32_at(word, 0x106, 12);
        for value in [1024u32, fc as u32, (word.len() / 512) as u32] {
            table.extend_from_slice(&value.to_le_bytes());
        }
        word.extend_from_slice(&page);
    })
}
