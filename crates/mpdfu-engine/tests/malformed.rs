//! Hostile-input acceptance tests.
//!
//! A corpus of at least 30 malformed/truncated fixtures must be
//! rejected with typed runtime errors (never a panic, hang, or
//! unbounded allocation), and a deterministic pseudo-random
//! truncation/mutation loop must only ever produce successful opens
//! with consistent inspection, or typed errors, within bounded time.

mod common;

use std::time::{Duration, Instant};

use common::{DocSpec, PageSpec, TestResult, build_bytes, build_document, encrypt_bytes, raw_pdf};
use mpdfu_engine::Document;

fn valid_bytes() -> TestResult<Vec<u8>> {
    build_bytes(&DocSpec {
        title: "Hostile Fixture".to_owned(),
        pages: vec![
            PageSpec::new("first page"),
            PageSpec::new("second page").with_image(),
        ],
        outlines: vec![("Only chapter".to_owned(), 1, 1)],
        annotations: true,
        ..DocSpec::default()
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn replace_at(bytes: &mut [u8], needle: &[u8], replacement: &[u8]) {
    assert_eq!(needle.len(), replacement.len());
    if let Some(pos) = find_subslice(bytes, needle) {
        bytes[pos..pos + needle.len()].copy_from_slice(replacement);
    }
}

/// Build the malformed corpus. Every entry is truncated, structurally
/// destroyed, or plain garbage: lenient xref reconstruction cannot
/// recover any of them into a document with a readable page tree.
fn malformed_corpus(valid: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut corpus: Vec<(String, Vec<u8>)> = Vec::new();

    // Truncations: absolute small sizes, then percentages of the file.
    for size in [
        0_usize, 1, 2, 4, 5, 8, 12, 20, 35, 50, 75, 100, 150, 200, 300,
    ] {
        corpus.push((
            format!("truncated-{size}"),
            valid[..size.min(valid.len())].to_vec(),
        ));
    }
    for percent in [10_usize, 20, 30, 40, 50, 55, 60, 65, 70] {
        let size = valid.len() * percent / 100;
        corpus.push((format!("truncated-{percent}pct"), valid[..size].to_vec()));
    }

    // Garbage inputs with no recoverable structure.
    corpus.push(("empty".to_owned(), Vec::new()));
    corpus.push(("header-only".to_owned(), b"%PDF-".to_vec()));
    corpus.push(("header-and-eof".to_owned(), b"%PDF-1.7\n%%EOF\n".to_vec()));
    corpus.push((
        "plain-text".to_owned(),
        b"this is not a pdf document\n".to_vec(),
    ));
    corpus.push(("bad-version".to_owned(), b"%PDF-9.9\n%%EOF\n".to_vec()));
    corpus.push(("alpha-version".to_owned(), b"%PDF-X.Y\n%%EOF\n".to_vec()));
    let binary: Vec<u8> = (0..=255_u8).cycle().take(1024).collect();
    corpus.push(("binary-cycle".to_owned(), binary));
    corpus.push(("all-ones".to_owned(), vec![0xFF_u8; 512]));
    corpus.push((
        "object-without-trailer".to_owned(),
        b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec(),
    ));

    // Header corruption: flip each magic byte in turn.
    for index in 0..5 {
        let mut mutated = valid.to_vec();
        mutated[index] ^= 0xFF;
        corpus.push((format!("header-byte-{index}"), mutated));
    }
    // Version characters destroyed.
    {
        let mut mutated = valid.to_vec();
        replace_at(&mut mutated, b"%PDF-1.7", b"%PDF-X.Y");
        corpus.push(("version-destroyed".to_owned(), mutated));
    }
    // Header removed entirely.
    corpus.push(("no-header".to_owned(), valid[10..].to_vec()));

    // Structural destruction the reader cannot recover from: the
    // catalog loses /Pages, and the page-tree root loses /Kids.
    {
        let mut mutated = valid.to_vec();
        if let Some(catalog_pos) = find_subslice(&mutated, b"/Catalog") {
            if let Some(rel) = find_subslice(&mutated[catalog_pos..], b"/Pages") {
                mutated[catalog_pos + rel + 1] = b'X';
            }
        }
        corpus.push(("catalog-pages-key-destroyed".to_owned(), mutated));
    }
    {
        let mut mutated = valid.to_vec();
        if let Some(kids_pos) = find_subslice(&mutated, b"/Kids") {
            mutated[kids_pos + 1] = b'X';
        }
        corpus.push(("pages-kids-key-destroyed".to_owned(), mutated));
    }

    corpus
}

/// Deeply nested arrays are not inherently corrupt (the parser accepts
/// them), so they are not part of the error corpus. They must still be
/// handled without stack overflow: a typed result either way.
#[test]
fn deep_nesting_never_overflows_the_stack() {
    for depth in [120_usize, 250, 400] {
        let deep = "[".repeat(depth) + &"]".repeat(depth);
        let objects = vec![
            (1_u32, format!("<< /Title (Deep) /Deep {deep} >>")),
            (
                2,
                "<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_owned(),
            ),
            (3, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()),
            (4, "<< /Type /Page /Parent 2 0 R >>".to_owned()),
        ];
        let bytes = raw_pdf(&objects, 3, 1, "1.7");
        match Document::open_from_bytes(&bytes, None) {
            Ok(doc) => {
                let info = doc.inspect();
                assert_eq!(info.page_count, 1, "depth {depth}");
            }
            Err(err) => assert_ne!(err.exit_code(), 0, "depth {depth}"),
        }
    }
}

#[test]
fn malformed_corpus_of_at_least_30_fixtures_is_rejected() -> TestResult<()> {
    let valid = valid_bytes()?;
    let corpus = malformed_corpus(&valid);
    assert!(
        corpus.len() >= 30,
        "corpus must hold at least 30 fixtures, has {}",
        corpus.len()
    );
    let started = Instant::now();
    for (name, bytes) in &corpus {
        let result = Document::open_from_bytes(bytes, None);
        match result {
            Ok(doc) => {
                return Err(format!(
                    "malformed fixture {name} unexpectedly opened with {} page(s)",
                    doc.page_count()
                )
                .into());
            }
            Err(err) => {
                // Plain (unencrypted) malformed input maps to the
                // unsupported-input category (exit 5), never to a
                // success code or an internal failure.
                assert_eq!(err.exit_code(), 5, "fixture {name}: {err}");
                assert!(!err.to_string().is_empty(), "fixture {name}");
            }
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "corpus rejection took {:?}",
        started.elapsed()
    );
    Ok(())
}

/// Next pseudo-random index in `0..bound` (0 when bound is 0).
fn random_below(state: &mut u64, bound: usize) -> usize {
    if bound == 0 {
        return 0;
    }
    let bound64 = u64::try_from(bound).unwrap_or(u64::MAX);
    usize::try_from(next_random(state) % bound64).unwrap_or(0)
}

fn next_random(state: &mut u64) -> u64 {
    // SplitMix-ish LCG with a fixed seed: fully deterministic runs.
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

#[test]
fn random_truncation_and_mutation_smoke_never_panics() -> TestResult<()> {
    let valid = valid_bytes()?;
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let started = Instant::now();
    let mut opened = 0_usize;
    let mut rejected = 0_usize;
    for iteration in 0..200_u32 {
        let mut mutated = valid.clone();
        let cut = random_below(&mut state, valid.len() + 1);
        mutated.truncate(cut);
        let flips = (next_random(&mut state) % 9) as usize;
        for _ in 0..flips {
            if mutated.is_empty() {
                break;
            }
            let pos = random_below(&mut state, mutated.len());
            let value = u8::try_from(next_random(&mut state) % 256).unwrap_or(0);
            mutated[pos] = value;
        }
        match Document::open_from_bytes(&mutated, None) {
            Ok(doc) => {
                opened += 1;
                let info = doc.inspect();
                assert_eq!(
                    info.pages.len(),
                    info.page_count as usize,
                    "iter {iteration}"
                );
                assert_eq!(info.page_count, doc.page_count(), "iter {iteration}");
                // Rendering a recovered document must be a typed
                // success or a typed error, never a panic.
                if iteration % 10 == 0 && doc.page_count() > 0 {
                    let first = doc.page_info(1)?;
                    if first.width_points <= 2000.0 && first.height_points <= 2000.0 {
                        match doc.render_page_at_dpi(1, 36.0) {
                            Ok(page) => {
                                assert_eq!(
                                    page.rgba8.len(),
                                    (page.width_px * page.height_px * 4) as usize
                                );
                            }
                            Err(err) => assert_ne!(err.exit_code(), 0),
                        }
                    }
                }
            }
            Err(err) => {
                rejected += 1;
                assert_ne!(err.exit_code(), 0, "iter {iteration}");
                assert!(
                    (1..=9).contains(&err.exit_code()),
                    "iter {iteration}: {err}"
                );
            }
        }
    }
    assert!(opened + rejected == 200);
    assert!(
        started.elapsed() < Duration::from_secs(120),
        "fuzz smoke took {:?}",
        started.elapsed()
    );
    Ok(())
}

#[test]
fn truncated_and_mutated_encrypted_inputs_are_typed_errors() -> TestResult<()> {
    let spec = DocSpec {
        pages: vec![PageSpec::new("classified")],
        ..DocSpec::default()
    };
    let mut doc = build_document(&spec)?;
    let valid = encrypt_bytes(&mut doc, common::EncryptKind::Aes128, "owner-x", "user-x")?;
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..60_u32 {
        let mut mutated = valid.clone();
        let cut = random_below(&mut state, valid.len() + 1);
        mutated.truncate(cut);
        let flips = (next_random(&mut state) % 7) as usize;
        for _ in 0..flips {
            if mutated.is_empty() {
                break;
            }
            let pos = random_below(&mut state, mutated.len());
            mutated[pos] = u8::try_from(next_random(&mut state) % 256).unwrap_or(0);
        }
        // Either password outcome is acceptable here (some mutations
        // only touch ciphertext), but it must be typed and panic-free.
        if let Err(err) = Document::open_from_bytes(&mutated, Some("user-x")) {
            assert_ne!(err.exit_code(), 0);
            let rendered = err.to_string();
            assert!(!rendered.contains("user-x"), "password leaked: {rendered}");
        }
    }
    Ok(())
}
