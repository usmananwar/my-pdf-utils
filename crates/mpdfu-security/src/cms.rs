//! CMS `SignedData` construction and verification for detached PAdES
//! Baseline B signatures.
//!
//! Signing produces a detached CMS container (`ETSI.CAdES.detached`
//! semantics: the PDF byte ranges are the message, nothing is
//! encapsulated) with the signed attributes PAdES requires:
//! `content-type` (`id-data`), `message-digest` (SHA-256 of the PDF
//! ranges), `signing-time` from the local system clock, and
//! `signing-certificate-v2` (ESS, SHA-256 certificate hash). The signer
//! certificate and its chain are embedded.
//!
//! RSA keys sign with PKCS#1 v1.5 and ECDSA keys are NIST P-256 (the
//! signature is the DER `Ecdsa-Sig-Value`). Verification checks the
//! signature over the DER re-encoding of the signed attributes, the
//! message digest, and the ESS certificate hash when present. It never
//! decides trust: that is the local trust check in [`crate::signing`].

use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{
    CertificateSet, DigestAlgorithmIdentifiers, EncapsulatedContentInfo, SignedData,
    SignerIdentifier, SignerInfo, SignerInfos,
};
use der::asn1::{Any, ObjectIdentifier, OctetString, SetOfVec, UtcTime};
use der::{Decode, Encode, Tag, Tagged};
use mpdfu_runtime::{MpdfuError, Result};
use spki::AlgorithmIdentifierOwned;
use x509_cert::Certificate;
use x509_cert::attr::{Attribute, AttributeValue, Attributes};
use x509_cert::time::Time;

use crate::certificate::{
    CertificateExt, DigestAlgorithm, SignatureBytes, SignerMaterial, verify_public_key,
};

/// `id-data` content type.
fn id_data() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.1")
}

/// `id-signedData` content type.
fn id_signed_data() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2")
}

/// `content-type` signed attribute.
fn attr_content_type() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.3")
}

/// `message-digest` signed attribute.
fn attr_message_digest() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.4")
}

/// `signing-time` signed attribute.
fn attr_signing_time() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.5")
}

/// `signing-certificate-v2` signed attribute (RFC 5035).
fn attr_signing_certificate_v2() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.2.47")
}

/// `rsaEncryption` algorithm.
fn rsa_encryption() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1")
}

/// `ecdsa-with-SHA256` algorithm.
fn ecdsa_with_sha256() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2")
}

/// Result of verifying one detached CMS container.
#[derive(Debug, Clone, Default)]
pub struct CmsVerification {
    /// Subject display name of the signer certificate, when found.
    pub signer_subject: Option<String>,
    /// Common name of the signer certificate, when found.
    pub signer_common_name: Option<String>,
    /// Issuer display name of the signer certificate, when found.
    pub signer_issuer: Option<String>,
    /// Serial number of the signer certificate as upper-case hex.
    pub signer_serial_hex: Option<String>,
    /// The signer certificate itself, when found.
    pub signer_certificate: Option<Certificate>,
    /// Every embedded certificate, leaf first when identifiable.
    pub embedded_certificates: Vec<Certificate>,
    /// `signing-time` attribute as `YYYY-MM-DDTHH:MM:SSZ`, when present.
    pub signing_time: Option<String>,
    /// Digest algorithm name, when supported.
    pub digest_algorithm: Option<String>,
    /// Signature algorithm name.
    pub signature_algorithm: Option<String>,
    /// Whether the signature over the signed attributes verifies.
    pub signature_valid: bool,
    /// Whether the message digest matches the covered bytes.
    pub message_digest_valid: bool,
    /// Whether the ESS certificate hash matched (`None` when absent).
    pub ess_cert_hash_valid: Option<bool>,
    /// Plain-language explanation of a parse or verification problem.
    pub detail: Option<String>,
}

impl CmsVerification {
    /// Whether every checked cryptographic property held.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.signature_valid && self.message_digest_valid && self.ess_cert_hash_valid != Some(false)
    }
}

fn algorithm_identifier(digest: DigestAlgorithm) -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned {
        oid: digest.oid(),
        parameters: None,
    }
}

fn attribute(oid: ObjectIdentifier, value: AttributeValue) -> Result<Attribute> {
    let mut values = SetOfVec::new();
    values
        .insert(value)
        .map_err(|err| MpdfuError::internal(format!("could not build an attribute: {err}")))?;
    Ok(Attribute { oid, values })
}

fn content_type_attribute() -> Result<Attribute> {
    let value = AttributeValue::new(Tag::ObjectIdentifier, id_data().as_bytes())
        .map_err(|err| MpdfuError::internal(format!("could not encode the content type: {err}")))?;
    attribute(attr_content_type(), value)
}

fn message_digest_attribute(digest: &[u8]) -> Result<Attribute> {
    let value = AttributeValue::new(Tag::OctetString, digest)
        .map_err(|err| MpdfuError::internal(format!("could not encode the digest: {err}")))?;
    attribute(attr_message_digest(), value)
}

fn signing_time_attribute(signing_time: der::DateTime) -> Result<Attribute> {
    let tag = if signing_time.year() < 1950 || signing_time.year() > 2049 {
        Tag::GeneralizedTime
    } else {
        Tag::UtcTime
    };
    let encoded = if tag == Tag::GeneralizedTime {
        der::asn1::GeneralizedTime::from_date_time(signing_time).to_der()
    } else {
        UtcTime::from_date_time(signing_time).and_then(|time| time.to_der())
    }
    .map_err(|err| MpdfuError::internal(format!("could not encode the signing time: {err}")))?;
    let value = AttributeValue::from_der(&encoded)
        .map_err(|err| MpdfuError::internal(format!("could not encode the signing time: {err}")))?;
    attribute(attr_signing_time(), value)
}

/// DER TLV with a minimal length encoding.
fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(tag);
    let length = content.len();
    if length < 0x80 {
        out.push(u8::try_from(length).unwrap_or(0x7f));
    } else {
        let bytes = (length as u64).to_be_bytes();
        let first = bytes
            .iter()
            .position(|byte| *byte != 0)
            .unwrap_or(bytes.len() - 1);
        let significant = &bytes[first..];
        out.push(0x80 | u8::try_from(significant.len()).unwrap_or(4));
        out.extend_from_slice(significant);
    }
    out.extend_from_slice(content);
    out
}

/// `SigningCertificateV2` with one `ESSCertIDv2` (SHA-256, no issuer serial).
fn signing_certificate_v2(certificate: &Certificate) -> Result<Vec<u8>> {
    let certificate_der = certificate
        .to_der()
        .map_err(|err| MpdfuError::internal(format!("could not encode the certificate: {err}")))?;
    let hash = DigestAlgorithm::Sha256.hash(&certificate_der);
    let ess_cert_id = der_tlv(0x30, &der_tlv(0x04, &hash));
    let certs = der_tlv(0x30, &ess_cert_id);
    Ok(der_tlv(0x30, &certs))
}

fn signing_certificate_attribute(certificate: &Certificate) -> Result<Attribute> {
    let encoded = signing_certificate_v2(certificate)?;
    let value = AttributeValue::from_der(&encoded).map_err(|err| {
        MpdfuError::internal(format!("could not encode the certificate hash: {err}"))
    })?;
    attribute(attr_signing_certificate_v2(), value)
}

/// Build a detached CMS `SignedData` for `message`.
///
/// # Errors
/// Internal category for encoding failures; usage category when the CMS
/// payload would exceed the PDF placeholder (checked by the caller).
pub fn build_detached_cms(
    material: &SignerMaterial,
    message: &[u8],
    signing_time: der::DateTime,
) -> Result<Vec<u8>> {
    let digest = DigestAlgorithm::Sha256;
    let message_digest = digest.hash(message);
    let mut attributes: Attributes = SetOfVec::new();
    for attribute in [
        content_type_attribute()?,
        message_digest_attribute(&message_digest)?,
        signing_time_attribute(signing_time)?,
        signing_certificate_attribute(material.leaf())?,
    ] {
        attributes
            .insert(attribute)
            .map_err(|err| MpdfuError::internal(format!("could not add an attribute: {err}")))?;
    }
    let attributes_der = attributes
        .to_der()
        .map_err(|err| MpdfuError::internal(format!("could not encode the attributes: {err}")))?;

    let signature = material.sign_sha256(&attributes_der)?;
    let (signature_algorithm, signature_bytes) = match signature {
        SignatureBytes::RsaPkcs1(bytes) => (
            AlgorithmIdentifierOwned {
                oid: rsa_encryption(),
                parameters: Some(Any::new(Tag::Null, []).map_err(|err| {
                    MpdfuError::internal(format!("could not encode the RSA parameters: {err}"))
                })?),
            },
            bytes,
        ),
        SignatureBytes::EcdsaP256Der(bytes) => (
            AlgorithmIdentifierOwned {
                oid: ecdsa_with_sha256(),
                parameters: None,
            },
            bytes,
        ),
    };

    let leaf = material.leaf();
    let signer_info = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: leaf.tbs_certificate().issuer().clone(),
            serial_number: leaf.tbs_certificate().serial_number().clone(),
        }),
        digest_alg: algorithm_identifier(digest),
        signed_attrs: Some(attributes),
        signature_algorithm,
        signature: OctetString::new(signature_bytes).map_err(|err| {
            MpdfuError::internal(format!("could not encode the signature value: {err}"))
        })?,
        unsigned_attrs: None,
    };

    let mut digest_algorithms = DigestAlgorithmIdentifiers::new();
    digest_algorithms
        .insert(algorithm_identifier(digest))
        .map_err(|err| MpdfuError::internal(format!("could not encode the digest: {err}")))?;

    let mut certificates = SetOfVec::new();
    for certificate in &material.chain {
        certificates
            .insert(CertificateChoices::Certificate(certificate.clone()))
            .map_err(|err| {
                MpdfuError::internal(format!("could not encode the certificates: {err}"))
            })?;
    }

    let signed_data = SignedData {
        version: CmsVersion::V1,
        digest_algorithms,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: id_data(),
            econtent: None,
        },
        certificates: Some(CertificateSet(certificates)),
        crls: None,
        signer_infos: SignerInfos::try_from(vec![signer_info]).map_err(|err| {
            MpdfuError::internal(format!("could not encode the signer info: {err}"))
        })?,
    };

    let signed_data_der = signed_data
        .to_der()
        .map_err(|err| MpdfuError::internal(format!("could not encode the CMS: {err}")))?;
    let content = Any::from(
        der::AnyRef::try_from(signed_data_der.as_slice()).map_err(|err| {
            MpdfuError::internal(format!("could not encode the CMS content: {err}"))
        })?,
    );
    let content_info = ContentInfo {
        content_type: id_signed_data(),
        content,
    };
    content_info
        .to_der()
        .map_err(|err| MpdfuError::internal(format!("could not encode the CMS: {err}")))
}

/// Read one DER TLV: `(tag, content, rest)`.
fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *input.first()?;
    let first_length = *input.get(1)?;
    let (length, header) = if first_length < 0x80 {
        (usize::from(first_length), 2)
    } else {
        let count = usize::from(first_length & 0x7f);
        if count == 0 || count > 4 {
            return None;
        }
        let mut length: usize = 0;
        for byte in input.get(2..2 + count)? {
            length = (length << 8) | usize::from(*byte);
        }
        (length, 2 + count)
    };
    let content = input.get(header..header + length)?;
    let rest = input.get(header + length..)?;
    Some((tag, content, rest))
}

/// Extract the certificate hash from a `SigningCertificateV2` value.
fn parse_signing_certificate_v2(der: &[u8]) -> Option<Vec<u8>> {
    let (tag, content, _) = read_tlv(der)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, content, _) = read_tlv(content)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, content, _) = read_tlv(content)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, content, _) = read_tlv(content)?;
    if tag == 0x30 {
        // hashAlgorithm present: skip it and read certHash.
        let (tag, content, _) = read_tlv(content)?;
        if tag == 0x04 {
            Some(content.to_vec())
        } else {
            None
        }
    } else if tag == 0x04 {
        Some(content.to_vec())
    } else {
        None
    }
}

fn attribute_value(attributes: &Attributes, oid: ObjectIdentifier) -> Option<&AttributeValue> {
    attributes
        .iter()
        .find(|attribute| attribute.oid == oid)
        .and_then(|attribute| attribute.values.iter().next())
}

fn find_certificate<'a>(
    certificates: &'a [Certificate],
    sid: &SignerIdentifier,
) -> Option<&'a Certificate> {
    match sid {
        SignerIdentifier::IssuerAndSerialNumber(issuer) => {
            certificates.iter().find(|certificate| {
                certificate.tbs_certificate().issuer() == &issuer.issuer
                    && certificate.tbs_certificate().serial_number() == &issuer.serial_number
            })
        }
        SignerIdentifier::SubjectKeyIdentifier(_) => certificates.first(),
    }
}

fn signature_algorithm_name(oid: ObjectIdentifier) -> String {
    if oid == rsa_encryption() {
        "rsa-pkcs1v15".to_owned()
    } else if oid == ecdsa_with_sha256() {
        "ecdsa-p256".to_owned()
    } else {
        format!("oid:{oid}")
    }
}

fn time_text(time: Time) -> String {
    let date = time.to_date_time();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        date.year(),
        date.month(),
        date.day(),
        date.hour(),
        date.minutes(),
        date.seconds()
    )
}

/// Verify a detached CMS `SignedData` against `message`.
///
/// Never panics on malformed input: parse and crypto problems are
/// reported in the returned [`CmsVerification`] with the boolean checks
/// false, so a caller can render one status vocabulary for every case.
#[must_use]
pub fn verify_detached_cms(cms_der: &[u8], message: &[u8]) -> CmsVerification {
    let mut report = CmsVerification::default();
    // `/Contents` is zero-padded to a fixed placeholder size; parse the
    // first DER value and ignore the padding instead of requiring the
    // whole buffer to be one message.
    let mut reader = match der::SliceReader::new(cms_der) {
        Ok(reader) => reader,
        Err(err) => {
            report.detail = Some(format!("the CMS container is malformed: {err}"));
            return report;
        }
    };
    let content_info = match ContentInfo::decode(&mut reader) {
        Ok(content_info) => content_info,
        Err(err) => {
            report.detail = Some(format!("the CMS container is malformed: {err}"));
            return report;
        }
    };
    if content_info.content_type != id_signed_data() {
        report.detail = Some("the CMS container is not SignedData".to_owned());
        return report;
    }
    let signed_data: SignedData = match content_info.content.decode_as() {
        Ok(signed_data) => signed_data,
        Err(err) => {
            report.detail = Some(format!("the CMS SignedData is malformed: {err}"));
            return report;
        }
    };
    if let Some(certificates) = &signed_data.certificates {
        for choice in certificates.0.iter() {
            if let CertificateChoices::Certificate(certificate) = choice {
                report.embedded_certificates.push(certificate.clone());
            }
        }
    }
    let Some(signer_info) = signed_data.signer_infos.0.iter().next() else {
        report.detail = Some("the CMS container has no signer".to_owned());
        return report;
    };
    report.signature_algorithm = Some(signature_algorithm_name(
        signer_info.signature_algorithm.oid,
    ));
    let digest = DigestAlgorithm::from_oid(signer_info.digest_alg.oid);
    report.digest_algorithm = digest.map(|digest| digest.as_str().to_owned());

    let Some(attributes) = &signer_info.signed_attrs else {
        report.detail = Some("the signer has no signed attributes".to_owned());
        return report;
    };
    let attributes_der = match attributes.to_der() {
        Ok(der) => der,
        Err(err) => {
            report.detail = Some(format!("the signed attributes are malformed: {err}"));
            return report;
        }
    };

    if let Some(certificate) = find_certificate(&report.embedded_certificates, &signer_info.sid) {
        report.signer_subject = Some(certificate.subject_display());
        report.signer_common_name = certificate.subject_common_name();
        report.signer_issuer = Some(certificate.issuer_display());
        report.signer_serial_hex = Some(crate::certificate::hex_upper(
            certificate.tbs_certificate().serial_number().as_bytes(),
        ));
        if let Some(digest) = digest {
            report.signature_valid = verify_public_key(
                certificate.tbs_certificate().subject_public_key_info(),
                digest,
                &attributes_der,
                signer_info.signature.as_bytes(),
            )
            .unwrap_or(false);
        }
        report.signer_certificate = Some(certificate.clone());
    } else {
        report.detail = Some("the signer certificate is not embedded".to_owned());
    }

    if let (Some(digest), Some(value)) =
        (digest, attribute_value(attributes, attr_message_digest()))
    {
        if value.tag() == Tag::OctetString {
            report.message_digest_valid = digest.hash(message) == value.value();
        }
    }

    if let Some(value) = attribute_value(attributes, attr_signing_time()) {
        if let Ok(time) = Time::from_der(&value.to_der().unwrap_or_default()) {
            report.signing_time = Some(time_text(time));
        }
    }

    if let Some(value) = attribute_value(attributes, attr_signing_certificate_v2()) {
        if let (Some(expected), Some(certificate)) = (
            parse_signing_certificate_v2(&value.to_der().unwrap_or_default()),
            &report.signer_certificate,
        ) {
            let actual = certificate
                .to_der()
                .map(|der| DigestAlgorithm::Sha256.hash(&der));
            report.ess_cert_hash_valid = actual.map(|actual| actual == expected).ok();
        } else {
            report.ess_cert_hash_valid = Some(false);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::{build_detached_cms, verify_detached_cms};
    use crate::certificate::{
        CertificateSubject, DigestAlgorithm, KeyAlgorithm, SelfSignedOptions, generate_self_signed,
    };
    use time::OffsetDateTime;

    fn date_time() -> der::DateTime {
        let now = OffsetDateTime::now_utc();
        der::DateTime::new(
            u16::try_from(now.year()).unwrap_or(1970),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
        )
        .unwrap_or(der::DateTime::INFINITY)
    }

    #[test]
    fn built_signature_verifies_and_tampering_is_detected()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        for algorithm in [KeyAlgorithm::EcdsaP256, KeyAlgorithm::Rsa] {
            let material = generate_self_signed(&SelfSignedOptions {
                subject: CertificateSubject::new("CMS Test"),
                algorithm,
                rsa_bits: 2048,
                ..SelfSignedOptions::default()
            })?;
            let message = b"detached message bytes";
            let cms = build_detached_cms(&material, message, date_time())?;
            let report = verify_detached_cms(&cms, message);
            assert!(report.signature_valid, "{algorithm:?}: {report:?}");
            assert!(report.message_digest_valid, "{algorithm:?}");
            assert_eq!(report.ess_cert_hash_valid, Some(true), "{algorithm:?}");
            assert_eq!(
                report.digest_algorithm.as_deref(),
                Some(DigestAlgorithm::Sha256.as_str())
            );
            assert!(report.signer_common_name.as_deref() == Some("CMS Test"));
            assert!(report.signing_time.is_some());

            // A different message breaks the message digest.
            let tampered = verify_detached_cms(&cms, b"other message");
            assert!(!tampered.message_digest_valid, "{algorithm:?}");

            // A flipped signature byte breaks the signature.
            let mut corrupted = cms.clone();
            let position = corrupted.len() / 2;
            corrupted[position] ^= 0x01;
            let corrupted_report = verify_detached_cms(&corrupted, message);
            assert!(
                !corrupted_report.is_valid(),
                "{algorithm:?}: corrupted CMS must not verify"
            );
        }
        Ok(())
    }

    #[test]
    fn garbage_is_reported_not_panicking() {
        let report = verify_detached_cms(b"not cms", b"message");
        assert!(!report.is_valid());
        assert!(report.detail.is_some());
    }
}
