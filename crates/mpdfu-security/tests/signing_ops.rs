//! End-to-end signing, verification, and clearing on generated fixtures.

use std::path::{Path, PathBuf};

use der::EncodePem;

use mpdfu_engine::{Document, PdfEngine};
use mpdfu_runtime::command::OperationContext;
use mpdfu_runtime::key_store::Secret;
use mpdfu_security::certificate::{
    CertificateStore, CertificateSubject, KeyAlgorithm, SelfSignedOptions, generate_self_signed,
};
use mpdfu_security::encryption::NoopObserver;
use mpdfu_security::signing::{
    ClearRequest, SignRequest, SigningCredential, SigningRequest, VerifyRequest,
    execute_signing_request,
};
use time::macros::datetime;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Minimal one-page PDF with a content stream.
fn raw_pdf() -> Vec<u8> {
    let content = "BT /F1 12 Tf 50 700 Td (page) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << >> >>".to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            content
        ),
    ];
    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, body).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn fixture(dir: &Path) -> TestResult<PathBuf> {
    let input = dir.join("plain.pdf");
    std::fs::write(&input, raw_pdf())?;
    Ok(input)
}

fn context() -> OperationContext {
    OperationContext {
        overwrite: true,
        yes: true,
        ..OperationContext::new()
    }
}

fn material(
    cn: &str,
    algorithm: KeyAlgorithm,
) -> TestResult<mpdfu_security::certificate::SignerMaterial> {
    Ok(generate_self_signed(&SelfSignedOptions {
        subject: CertificateSubject {
            common_name: cn.to_owned(),
            organization: Some("Example".to_owned()),
            country: Some("US".to_owned()),
            ..CertificateSubject::default()
        },
        algorithm,
        rsa_bits: 2048,
        validity_days: 30,
        label: Some(cn.to_owned()),
    })?)
}

fn store_material(
    dir: &Path,
    passphrase: &str,
    material: &mpdfu_security::certificate::SignerMaterial,
) -> TestResult<PathBuf> {
    let keys = dir.join("keys");
    CertificateStore::new(&keys, &Secret::from_text(passphrase)).save(material)?;
    Ok(keys)
}

fn trust_file(
    dir: &Path,
    material: &mpdfu_security::certificate::SignerMaterial,
) -> TestResult<PathBuf> {
    let path = dir.join(format!("trust-{}.pem", material.label));
    let mut text = String::new();
    for certificate in &material.chain {
        text.push_str(&certificate.to_pem(der::pem::LineEnding::LF)?);
    }
    std::fs::write(&path, text)?;
    Ok(path)
}

fn sign(
    input: &Path,
    output: &Path,
    keys: &Path,
    passphrase: &str,
    label: &str,
    visible: bool,
) -> TestResult<mpdfu_runtime::CommandOutcome> {
    let request = SigningRequest::Sign(SignRequest {
        input: input.to_path_buf(),
        output: Some(output.to_path_buf()),
        credential: SigningCredential::KeyStore {
            dir: keys.to_path_buf(),
            passphrase: Secret::from_text(passphrase),
            label: label.to_owned(),
        },
        field_name: None,
        page: 1,
        visible,
        rect: None,
        name: Some("Test Signer".to_owned()),
        reason: Some("testing".to_owned()),
        location: Some("Test Lab".to_owned()),
        label: Some("mpdfu test".to_owned()),
        image: None,
        signing_time: Some(datetime!(2026-12-16 10:00:00 +1)),
    });
    Ok(execute_signing_request(
        &request,
        &context(),
        &mut NoopObserver,
    )?)
}

fn verify(
    input: &Path,
    trust: &[PathBuf],
) -> TestResult<mpdfu_security::signing::VerificationReport> {
    let document = PdfEngine::new().open(input, None)?;
    let anchors = mpdfu_security::certificate::load_trust_anchors(trust)?;
    let revocation = mpdfu_security::certificate::RevocationList::default();
    Ok(mpdfu_security::signing::verify_document_with(
        &document,
        input,
        &anchors,
        &revocation,
        std::time::SystemTime::now(),
    )?)
}

#[test]
#[allow(clippy::too_many_lines)] // One end-to-end scenario.
fn sign_verify_and_clear_roundtrip() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path())?;
    let passphrase = "keystore-passphrase";
    let first_material = material("Roundtrip Signer", KeyAlgorithm::EcdsaP256)?;
    let keys = store_material(dir.path(), passphrase, &first_material)?;
    let trust = trust_file(dir.path(), &first_material)?;

    // One visible signature.
    let signed = dir.path().join("signed.pdf");
    let outcome = sign(&input, &signed, &keys, passphrase, "Roundtrip Signer", true)?;
    assert_eq!(
        outcome.data.as_ref().and_then(|d| d["visible"].as_bool()),
        Some(true)
    );
    assert_eq!(
        outcome.data.as_ref().and_then(|d| d["subfilter"].as_str()),
        Some("ETSI.CAdES.detached")
    );
    let bytes = std::fs::read(&signed)?;
    assert!(
        bytes.starts_with(&raw_pdf()[..20]),
        "original bytes preserved"
    );

    // The signature is valid and trusted against the generated certificate.
    let report = verify(&signed, &[trust.clone()])?;
    assert_eq!(report.signatures.len(), 1);
    assert!(report.all_valid_and_trusted, "{report:?}");
    assert_eq!(
        report.signatures[0].modification,
        mpdfu_security::signing::MODIFICATION_INTACT
    );

    // Without a trust anchor it verifies cryptographically but is untrusted.
    let untrusted = verify(&signed, &[])?;
    assert_eq!(
        untrusted.signatures[0].trust,
        mpdfu_security::signing::TRUST_UNTRUSTED
    );
    assert_eq!(
        untrusted.signatures[0].integrity,
        mpdfu_security::signing::INTEGRITY_VALID
    );
    assert!(!untrusted.all_valid_and_trusted);

    // A second signature keeps the first one verifiable.
    let second_material = material("Second Signer", KeyAlgorithm::EcdsaP256)?;
    let second_keys = dir.path().join("keys2");
    CertificateStore::new(&second_keys, &Secret::from_text(passphrase)).save(&second_material)?;
    let second_trust = trust_file(dir.path(), &second_material)?;
    let twice = dir.path().join("twice.pdf");
    sign(
        &signed,
        &twice,
        &second_keys,
        passphrase,
        "Second Signer",
        false,
    )?;
    let report = verify(&twice, &[trust.clone(), second_trust])?;
    assert_eq!(report.signatures.len(), 2, "{report:?}");
    assert!(report.all_valid_and_trusted, "{report:?}");
    assert_eq!(
        report.signatures[0].modification,
        mpdfu_security::signing::MODIFICATION_UPDATED
    );
    assert_eq!(
        report.signatures[1].modification,
        mpdfu_security::signing::MODIFICATION_INTACT
    );

    // Tampering with the first revision breaks the first signature only.
    let mut tampered = std::fs::read(&twice)?;
    let position = tampered
        .windows(4)
        .position(|window| window == b"page")
        .ok_or("content marker")?;
    tampered[position] = b'P';
    let tampered_path = dir.path().join("tampered.pdf");
    std::fs::write(&tampered_path, &tampered)?;
    let report = verify(
        &tampered_path,
        &[trust.clone(), trust_file(dir.path(), &second_material)?],
    )?;
    assert_eq!(
        report.signatures[0].integrity,
        mpdfu_security::signing::INTEGRITY_INVALID
    );
    assert_eq!(
        report.signatures[1].integrity,
        mpdfu_security::signing::INTEGRITY_INVALID
    );
    assert!(!report.all_valid_and_trusted);

    // Clear all signatures and confirm the raw output has none left.
    let cleared = dir.path().join("cleared.pdf");
    let request = SigningRequest::Clear(ClearRequest {
        input: twice.clone(),
        output: Some(cleared.clone()),
        selection: mpdfu_engine::SignatureSelection::All,
        confirmed: true,
    });
    let outcome = execute_signing_request(&request, &context(), &mut NoopObserver)?;
    assert_eq!(
        outcome.data.as_ref().and_then(|d| d["remaining"].as_u64()),
        Some(0)
    );
    let raw = std::fs::read(&cleared)?;
    for marker in [
        b"/Type /Sig".as_slice(),
        b"/FT /Sig".as_slice(),
        b"/ByteRange".as_slice(),
        b"/ETSI.CAdES.detached".as_slice(),
    ] {
        assert!(
            !raw.windows(marker.len()).any(|window| window == marker),
            "marker {:?} survived clearing",
            String::from_utf8_lossy(marker)
        );
    }
    let reopened = PdfEngine::new().open(&cleared, None)?;
    assert!(reopened.signature_entries().is_empty());

    // Verifying the cleared file is a completed negative result.
    let request = SigningRequest::Verify(VerifyRequest {
        input: cleared,
        trust: Vec::new(),
        revocation: None,
    });
    let error = execute_signing_request(&request, &context(), &mut NoopObserver)
        .err()
        .ok_or("cleared file must verify negatively")?;
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("no signatures"));
    Ok(())
}

#[test]
fn wrong_keystore_passphrase_is_a_password_error() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path())?;
    let material = material("Passphrase Signer", KeyAlgorithm::EcdsaP256)?;
    let keys = store_material(dir.path(), "right-passphrase", &material)?;
    let request = SigningRequest::Sign(SignRequest {
        input,
        output: Some(dir.path().join("out.pdf")),
        credential: SigningCredential::KeyStore {
            dir: keys,
            passphrase: Secret::from_text("wrong-passphrase"),
            label: "Passphrase Signer".to_owned(),
        },
        field_name: None,
        page: 1,
        visible: false,
        rect: None,
        name: None,
        reason: None,
        location: None,
        label: None,
        image: None,
        signing_time: None,
    });
    let error = execute_signing_request(&request, &context(), &mut NoopObserver)
        .err()
        .ok_or("wrong passphrase must fail")?;
    assert_eq!(error.exit_code(), 4);
    assert!(!error.to_string().contains("wrong-passphrase"));
    assert!(!dir.path().join("out.pdf").exists());
    Ok(())
}

#[test]
fn no_private_key_or_passphrase_stays_in_plaintext() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let passphrase = "sentinel-keystore-passphrase-4f2a";
    let material = material("Secret Sentinel", KeyAlgorithm::EcdsaP256)?;
    let keys = store_material(dir.path(), passphrase, &material)?;
    for entry in std::fs::read_dir(&keys)? {
        let entry = entry?;
        let text = String::from_utf8_lossy(&std::fs::read(entry.path())?).into_owned();
        assert!(!text.contains(passphrase));
        assert!(!text.contains("PRIVATE KEY"));
    }
    // The signed output never embeds the private key either.
    let input = fixture(dir.path())?;
    let signed = dir.path().join("signed.pdf");
    sign(&input, &signed, &keys, passphrase, "Secret Sentinel", false)?;
    let text = String::from_utf8_lossy(&std::fs::read(&signed)?).into_owned();
    assert!(!text.contains("PRIVATE KEY"));
    let document = Document::open(&signed, None)?;
    assert_eq!(document.signature_entries().len(), 1);
    Ok(())
}

#[test]
fn pkcs12_roundtrip_and_wrong_password() -> TestResult<()> {
    use mpdfu_security::certificate::load_pkcs12;

    let dir = tempfile::tempdir()?;
    let material = material("P12 Roundtrip", KeyAlgorithm::EcdsaP256)?;
    let password = Secret::from_text("p12-passphrase");
    let bundle = material.to_pkcs12(&password)?;
    let path = dir.path().join("bundle.p12");
    std::fs::write(&path, &bundle)?;

    let imported = load_pkcs12(&path, &password, Some("imported"))?;
    assert_eq!(imported.leaf(), material.leaf());
    assert_eq!(imported.label, "imported");

    let wrong = load_pkcs12(&path, &Secret::from_text("wrong-passphrase"), None)
        .err()
        .ok_or("wrong password must fail")?;
    assert_eq!(wrong.exit_code(), 4);
    assert!(!wrong.to_string().contains("wrong-passphrase"));

    let corrupt_path = dir.path().join("corrupt.p12");
    std::fs::write(&corrupt_path, b"not a pkcs12 bundle")?;
    let corrupt = load_pkcs12(&corrupt_path, &password, None)
        .err()
        .ok_or("corrupt bundle must fail")?;
    assert_eq!(corrupt.exit_code(), 5);
    Ok(())
}

#[test]
fn verification_matrix_reports_expired_revoked_and_modified() -> TestResult<()> {
    use mpdfu_security::certificate::RevocationList;
    use mpdfu_security::signing::{CERT_EXPIRED, CERT_REVOKED, MODIFICATION_MODIFIED};

    let dir = tempfile::tempdir()?;
    let input = fixture(dir.path())?;
    let passphrase = "matrix-passphrase";
    let material = material("Matrix Signer", KeyAlgorithm::EcdsaP256)?;
    let keys = store_material(dir.path(), passphrase, &material)?;
    let trust = trust_file(dir.path(), &material)?;
    let signed = dir.path().join("matrix-signed.pdf");
    sign(&input, &signed, &keys, passphrase, "Matrix Signer", false)?;

    let document = PdfEngine::new().open(&signed, None)?;
    let anchors = mpdfu_security::certificate::load_trust_anchors(&[trust.clone()])?;
    let now = std::time::SystemTime::now();
    let future = now + std::time::Duration::from_secs(10 * 365 * 86_400);
    let report = mpdfu_security::signing::verify_document_with(
        &document,
        &signed,
        &anchors,
        &RevocationList::default(),
        future,
    )?;
    assert_eq!(report.signatures[0].certificate, CERT_EXPIRED);
    assert!(!report.all_valid_and_trusted);

    let revocation_path = dir.path().join("revoked.json");
    std::fs::write(
        &revocation_path,
        format!(r#"{{"revoked": ["{}"]}}"#, material.info().serial_hex),
    )?;
    let revocation = RevocationList::load(Some(&revocation_path))?;
    let report = mpdfu_security::signing::verify_document_with(
        &document,
        &signed,
        &anchors,
        &revocation,
        now,
    )?;
    assert_eq!(report.signatures[0].certificate, CERT_REVOKED);
    assert!(report.signatures[0].revoked);
    assert!(!report.all_valid_and_trusted);

    // Bytes after the signed revision are a post-signing modification.
    let mut modified = std::fs::read(&signed)?;
    modified.extend_from_slice(b"\n%unsigned change after signing\n");
    let modified_path = dir.path().join("modified.pdf");
    std::fs::write(&modified_path, &modified)?;
    let report = verify(&modified_path, &[trust])?;
    assert_eq!(report.signatures[0].modification, MODIFICATION_MODIFIED);
    assert!(!report.all_valid_and_trusted);
    Ok(())
}
