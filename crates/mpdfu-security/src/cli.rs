//! CLI handler module for the security verbs (domain-owned).
//!
//! The CLI frontend aggregates this crate's [`super::HANDLERS`] table and
//! dispatches here. `encrypt`, `decrypt`, and `permissions` parse their
//! verb-specific flags, build a [`SecurityRequest`], and run it through
//! the shared executor; `sign`, `verify`, and `clear` parse their own
//! flags and run through the signing executor. `verify` returns a
//! completed negative result as the runtime `verification-negative`
//! error (exit `1`); every other failure follows the runtime taxonomy.
//!
//! Password values are moved into zeroizing [`Secret`]s as soon as they are
//! parsed and are never echoed in errors or help text.

use std::path::PathBuf;

use der::EncodePem;
use mpdfu_engine::{PageBox, Permission};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, Result, VerbHandler};

use crate::certificate::{CertificateSubject, KeyAlgorithm};
use crate::encryption::{NoopObserver, PermissionEdits, SecurityRequest, execute_request};
use crate::signing::{
    ClearRequest, KeyStoreTarget, SignRequest, SigningCredential, SigningRequest, VerifyRequest,
    execute_signing_request, list_certificates, self_signed_options,
};

/// Usage text for `encrypt` (also shown in `--help` and the grammar).
pub const ENCRYPT_USAGE: &str = concat!(
    "<INPUT> [--out <PATH>] [--user-password <PW>] [--owner-password <PW>] ",
    "[--allow-<PERM> | --deny-<PERM>]... ",
    "(permissions: print, modify, copy, annotate, fill-forms, assemble, high-quality-print; ",
    "extract is an alias of copy)"
);

/// Usage text for `decrypt`.
pub const DECRYPT_USAGE: &str = "<INPUT> [--out <PATH>]";

/// Usage text for `permissions`.
pub const PERMISSIONS_USAGE: &str = concat!(
    "<INPUT> [--out <PATH>] [--user-password <PW>] [--owner-password <PW>] ",
    "[--allow-<PERM> | --deny-<PERM>]... ",
    "(no permission flags inspects the document)"
);

/// Dispatch one security invocation to its verb handler.
///
/// # Errors
/// Parsing errors are usage errors (exit `2`); document failures follow
/// the runtime taxonomy (password exit `4`, unsupported exit `5`,
/// collision exit `6`, and so on). Stub verbs return the not-implemented
/// usage error.
pub fn dispatch(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    match invocation.verb.as_str() {
        "encrypt" => encrypt(invocation),
        "decrypt" => decrypt(invocation),
        "permissions" => permissions(invocation),
        "sign" => sign(invocation),
        "verify" => verify(invocation),
        "clear" => clear(invocation),
        other => Err(MpdfuError::usage(format!(
            "unknown command '{other}' for the security domain"
        ))),
    }
}

fn encrypt(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_args(&invocation.args, Verb::Encrypt)?;
    let input = args.input;
    let request = SecurityRequest::Encrypt {
        input,
        output: args.out,
        user_password: args.user_password,
        owner_password: args.owner_password,
        permissions: args.permissions,
    };
    execute_request(&request, &invocation.context, &mut NoopObserver)
}

fn decrypt(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_args(&invocation.args, Verb::Decrypt)?;
    let request = SecurityRequest::Decrypt {
        input: args.input,
        output: args.out,
    };
    execute_request(&request, &invocation.context, &mut NoopObserver)
}

fn permissions(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_args(&invocation.args, Verb::Permissions)?;
    let request = SecurityRequest::Permissions {
        input: args.input,
        output: args.out,
        user_password: args.user_password,
        owner_password: args.owner_password,
        permissions: args.permissions,
    };
    execute_request(&request, &invocation.context, &mut NoopObserver)
}

/// Which verb is parsing (controls which flags are accepted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Encrypt,
    Decrypt,
    Permissions,
    Sign,
    Verify,
    Clear,
}

impl Verb {
    fn name(self) -> &'static str {
        match self {
            Self::Encrypt => "encrypt",
            Self::Decrypt => "decrypt",
            Self::Permissions => "permissions",
            Self::Sign => "sign",
            Self::Verify => "verify",
            Self::Clear => "clear",
        }
    }
}

/// Parsed verb-specific arguments.
#[derive(Debug, Default)]
struct Args {
    input: PathBuf,
    out: Option<PathBuf>,
    user_password: Option<Secret>,
    owner_password: Option<Secret>,
    permissions: PermissionEdits,
}

/// Split `--name=value` into its parts.
fn split_flag(token: &str) -> (&str, Option<&str>) {
    match token.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (token, None),
    }
}

/// Consume the value of a flag, either inline (`--flag=value`) or from the
/// next token.
fn take_value<'a>(
    inline: Option<&'a str>,
    tokens: &'a [String],
    index: &mut usize,
    flag: &str,
    verb: Verb,
) -> Result<&'a str> {
    if let Some(value) = inline {
        return Ok(value);
    }
    *index += 1;
    tokens
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| missing_value(flag, verb))
}

fn missing_value(flag: &str, verb: Verb) -> MpdfuError {
    MpdfuError::usage(format!(
        "option '{flag}' for '{}' needs a value",
        verb.name()
    ))
}

fn unknown_option(flag: &str, verb: Verb) -> MpdfuError {
    MpdfuError::usage(format!(
        "unknown option '{flag}' for '{}' (run 'mpdfu {} --help')",
        verb.name(),
        verb.name()
    ))
}

/// Parse a permission name used after `--allow-`/`--deny-`.
fn permission_from_name(name: &str) -> Option<Permission> {
    match name {
        "print" => Some(Permission::Print),
        "modify" => Some(Permission::Modify),
        "copy" | "extract" => Some(Permission::Copy),
        "annotate" => Some(Permission::Annotate),
        "fill-forms" => Some(Permission::FillForms),
        "assemble" => Some(Permission::Assemble),
        "high-quality-print" => Some(Permission::HighQualityPrint),
        _ => None,
    }
}

fn parse_args(tokens: &[String], verb: Verb) -> Result<Args> {
    let mut args = Args::default();
    let mut input: Option<PathBuf> = None;
    let mut positional_only = false;
    let mut index = 0_usize;
    while let Some(token) = tokens.get(index) {
        if positional_only {
            set_input(&mut input, token, verb)?;
            index += 1;
            continue;
        }
        if token == "--" {
            positional_only = true;
            index += 1;
            continue;
        }
        let (flag, inline) = split_flag(token);
        match flag {
            "--out" => {
                let value = take_value(inline, tokens, &mut index, flag, verb)?;
                args.out = Some(PathBuf::from(value));
            }
            "--user-password" if verb != Verb::Decrypt => {
                let value = take_value(inline, tokens, &mut index, flag, verb)?;
                args.user_password = Some(Secret::from_text(value));
            }
            "--owner-password" if verb != Verb::Decrypt => {
                let value = take_value(inline, tokens, &mut index, flag, verb)?;
                args.owner_password = Some(Secret::from_text(value));
            }
            _ if verb != Verb::Decrypt && flag.starts_with("--allow-") => {
                let name = &flag["--allow-".len()..];
                let permission =
                    permission_from_name(name).ok_or_else(|| unknown_permission(name, verb))?;
                args.permissions.set(permission, true)?;
            }
            _ if verb != Verb::Decrypt && flag.starts_with("--deny-") => {
                let name = &flag["--deny-".len()..];
                let permission =
                    permission_from_name(name).ok_or_else(|| unknown_permission(name, verb))?;
                args.permissions.set(permission, false)?;
            }
            _ if flag.starts_with('-') && flag != "-" => {
                return Err(unknown_option(flag, verb));
            }
            _ => set_input(&mut input, token, verb)?,
        }
        index += 1;
    }
    args.input = input.ok_or_else(|| {
        MpdfuError::usage(format!(
            "'{}' needs an input document (run 'mpdfu {} --help')",
            verb.name(),
            verb.name()
        ))
    })?;
    Ok(args)
}

fn set_input(slot: &mut Option<PathBuf>, token: &str, verb: Verb) -> Result<()> {
    if slot.is_some() {
        return Err(MpdfuError::usage(format!(
            "'{}' takes exactly one input document (run 'mpdfu {} --help')",
            verb.name(),
            verb.name()
        )));
    }
    *slot = Some(PathBuf::from(token));
    Ok(())
}

fn unknown_permission(name: &str, verb: Verb) -> MpdfuError {
    MpdfuError::usage(format!(
        "unknown permission '{name}' for '{}'; use print, modify, copy (or extract), annotate, \
         fill-forms, assemble, or high-quality-print",
        verb.name()
    ))
}

// ---------------------------------------------------------------------------
// Signing verbs
// ---------------------------------------------------------------------------

/// Parsed arguments of `sign`.
// The switches mirror the documented CLI flags one-to-one.
#[allow(clippy::struct_excessive_bools)]
struct SignArgs {
    input: Option<PathBuf>,
    out: Option<PathBuf>,
    pkcs12: Option<PathBuf>,
    pkcs12_password: Option<Secret>,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    key_password: Option<Secret>,
    keystore: Option<PathBuf>,
    keystore_passphrase: Option<Secret>,
    cert_label: Option<String>,
    generate: bool,
    subject: CertificateSubject,
    valid_days: Option<u32>,
    key_algorithm: Option<KeyAlgorithm>,
    key_bits: Option<usize>,
    label: Option<String>,
    visible: bool,
    invisible_explicit: bool,
    rect_given: bool,
    page: u32,
    rect: Option<PageBox>,
    reason: Option<String>,
    location: Option<String>,
    name: Option<String>,
    image: Option<PathBuf>,
    field: Option<String>,
    list_certificates: bool,
    export_certificate: Option<String>,
}

impl Default for SignArgs {
    fn default() -> Self {
        Self {
            input: None,
            out: None,
            pkcs12: None,
            pkcs12_password: None,
            cert: None,
            key: None,
            key_password: None,
            keystore: None,
            keystore_passphrase: None,
            cert_label: None,
            generate: false,
            subject: CertificateSubject::default(),
            valid_days: None,
            key_algorithm: None,
            key_bits: None,
            label: None,
            visible: false,
            invisible_explicit: false,
            rect_given: false,
            page: 1,
            rect: None,
            reason: None,
            location: None,
            name: None,
            image: None,
            field: None,
            list_certificates: false,
            export_certificate: None,
        }
    }
}

impl SignArgs {
    fn store_target(&self) -> Result<Option<KeyStoreTarget>> {
        match (&self.keystore, &self.keystore_passphrase) {
            (Some(dir), Some(passphrase)) => Ok(Some(KeyStoreTarget {
                dir: dir.clone(),
                passphrase: passphrase.clone(),
            })),
            (Some(_), None) => Err(MpdfuError::usage(
                "--keystore needs --keystore-passphrase (the key store is encrypted)",
            )),
            (None, Some(_)) => Err(MpdfuError::usage("--keystore-passphrase needs --keystore")),
            (None, None) => Ok(None),
        }
    }

    fn credential(&self) -> Result<SigningCredential> {
        let store = self.store_target()?;
        let modes = usize::from(self.pkcs12.is_some())
            + usize::from(self.cert.is_some() || self.key.is_some())
            + usize::from(self.generate)
            + usize::from(self.cert_label.is_some());
        if modes > 1 {
            return Err(MpdfuError::usage(
                "choose exactly one certificate source: --pkcs12, --cert/--key, \
                 --keystore with --cert-label, or --generate-self-signed",
            ));
        }
        if let Some(bundle) = &self.pkcs12 {
            return Ok(SigningCredential::Pkcs12 {
                path: bundle.clone(),
                password: self
                    .pkcs12_password
                    .clone()
                    .unwrap_or_else(|| Secret::from_text("")),
                label: self.label.clone(),
                store,
            });
        }
        if self.cert.is_some() || self.key.is_some() {
            let certificate = self.cert.clone().ok_or_else(|| {
                MpdfuError::usage("--key needs the matching certificate with --cert")
            })?;
            let key = self.key.clone().ok_or_else(|| {
                MpdfuError::usage("--cert needs the matching private key with --key")
            })?;
            return Ok(SigningCredential::Pem {
                certificate,
                key,
                key_password: self.key_password.clone(),
                label: self.label.clone(),
                store,
            });
        }
        if self.generate {
            let target = store.clone().ok_or_else(|| {
                MpdfuError::usage(
                    "--generate-self-signed stores the private key in the protected key store; \
                     pass --keystore <DIR> --keystore-passphrase <PW>",
                )
            })?;
            if self.subject.common_name.trim().is_empty() {
                return Err(MpdfuError::usage(
                    "--generate-self-signed needs --subject-cn <NAME>",
                ));
            }
            let options = self_signed_options(
                self.subject.clone(),
                self.valid_days,
                self.key_algorithm,
                self.key_bits,
                self.label.clone(),
            );
            return Ok(SigningCredential::GenerateSelfSigned {
                dir: target.dir,
                passphrase: target.passphrase,
                options,
            });
        }
        if let Some(label) = &self.cert_label {
            let target = store.clone().ok_or_else(|| {
                MpdfuError::usage("--cert-label needs --keystore <DIR> --keystore-passphrase <PW>")
            })?;
            return Ok(SigningCredential::KeyStore {
                dir: target.dir,
                passphrase: target.passphrase,
                label: label.clone(),
            });
        }
        Err(MpdfuError::usage(
            "no certificate source: pass --pkcs12, --cert with --key, --keystore with \
             --cert-label, or --keystore with --generate-self-signed",
        ))
    }
}

fn parse_rect(text: &str) -> Result<PageBox> {
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(MpdfuError::usage(
            "--rect needs four comma-separated numbers: X,Y,WIDTH,HEIGHT",
        ));
    }
    let mut values = [0.0_f64; 4];
    for (slot, part) in values.iter_mut().zip(parts.iter()) {
        *slot = part
            .parse::<f64>()
            .map_err(|_| MpdfuError::usage("--rect values must be numbers: X,Y,WIDTH,HEIGHT"))?;
    }
    let [x, y, width, height] = values;
    if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite())
        || width <= 0.0
        || height <= 0.0
    {
        return Err(MpdfuError::usage(
            "--rect width and height must be positive finite numbers",
        ));
    }
    Ok(PageBox {
        x1: x,
        y1: y,
        x2: x + width,
        y2: y + height,
    })
}

fn parse_number<T: std::str::FromStr>(value: &str, flag: &str) -> Result<T> {
    value
        .parse::<T>()
        .map_err(|_| MpdfuError::usage(format!("option '{flag}' needs a number, got '{value}'")))
}

fn parse_sign_args(tokens: &[String]) -> Result<SignArgs> {
    let mut args = SignArgs::default();
    let mut positional_only = false;
    let mut index = 0_usize;
    while let Some(token) = tokens.get(index) {
        if positional_only {
            set_sign_input(&mut args, token)?;
            index += 1;
            continue;
        }
        if token == "--" {
            positional_only = true;
            index += 1;
            continue;
        }
        let (flag, inline) = split_flag(token);
        let mut value = || take_value(inline, tokens, &mut index, flag, Verb::Sign);
        match flag {
            "--out" => args.out = Some(PathBuf::from(value()?)),
            "--pkcs12" => args.pkcs12 = Some(PathBuf::from(value()?)),
            "--pkcs12-password" | "--cert-password" => {
                args.pkcs12_password = Some(Secret::from_text(value()?));
            }
            "--cert" => args.cert = Some(PathBuf::from(value()?)),
            "--key" => args.key = Some(PathBuf::from(value()?)),
            "--key-password" => args.key_password = Some(Secret::from_text(value()?)),
            "--keystore" => args.keystore = Some(PathBuf::from(value()?)),
            "--keystore-passphrase" => {
                args.keystore_passphrase = Some(Secret::from_text(value()?));
            }
            "--cert-label" => args.cert_label = Some(value()?.to_owned()),
            "--label" => args.label = Some(value()?.to_owned()),
            "--generate-self-signed" => args.generate = true,
            "--subject-cn" => value()?.clone_into(&mut args.subject.common_name),
            "--subject-o" => args.subject.organization = Some(value()?.to_owned()),
            "--subject-ou" => args.subject.organizational_unit = Some(value()?.to_owned()),
            "--subject-c" => args.subject.country = Some(value()?.to_owned()),
            "--subject-st" => args.subject.state = Some(value()?.to_owned()),
            "--subject-l" => args.subject.locality = Some(value()?.to_owned()),
            "--subject-email" => args.subject.email = Some(value()?.to_owned()),
            "--valid-days" => args.valid_days = Some(parse_number(value()?, flag)?),
            "--key-algorithm" => {
                let text = value()?;
                args.key_algorithm = Some(KeyAlgorithm::parse(text).ok_or_else(|| {
                    MpdfuError::usage("--key-algorithm must be 'rsa' or 'ecdsa-p256'")
                })?);
            }
            "--key-bits" => args.key_bits = Some(parse_number(value()?, flag)?),
            "--visible" => args.visible = true,
            "--invisible" => {
                args.visible = false;
                args.invisible_explicit = true;
            }
            "--page" => args.page = parse_number(value()?, flag)?,
            "--rect" => {
                args.rect = Some(parse_rect(value()?)?);
                args.rect_given = true;
            }
            "--reason" => args.reason = Some(value()?.to_owned()),
            "--location" => args.location = Some(value()?.to_owned()),
            "--name" => args.name = Some(value()?.to_owned()),
            "--image" => args.image = Some(PathBuf::from(value()?)),
            "--field" => args.field = Some(value()?.to_owned()),
            "--list-certificates" | "--list-certs" => args.list_certificates = true,
            "--export-certificate" => args.export_certificate = Some(value()?.to_owned()),
            _ if flag.starts_with('-') && flag != "-" => {
                return Err(unknown_option(flag, Verb::Sign));
            }
            _ => set_sign_input(&mut args, token)?,
        }
        index += 1;
    }
    if args.list_certificates || args.export_certificate.is_some() {
        if args.input.is_some() {
            return Err(MpdfuError::usage(
                "--list-certificates/--export-certificate do not take an input document",
            ));
        }
    } else if args.input.is_none() {
        return Err(MpdfuError::usage(
            "'sign' needs an input document (run 'mpdfu sign --help')",
        ));
    }
    if args.invisible_explicit && args.rect_given {
        return Err(MpdfuError::usage(
            "--rect places a visible signature and conflicts with --invisible",
        ));
    }
    if args.rect_given {
        args.visible = true;
    }
    if args.image.is_some() && !args.visible {
        return Err(MpdfuError::usage(
            "--image needs a visible signature (--visible)",
        ));
    }
    if args.page == 0 {
        return Err(MpdfuError::usage("--page is 1-based"));
    }
    Ok(args)
}

fn set_sign_input(args: &mut SignArgs, token: &str) -> Result<()> {
    if args.input.is_some() {
        return Err(MpdfuError::usage("'sign' takes exactly one input document"));
    }
    args.input = Some(PathBuf::from(token));
    Ok(())
}

fn sign(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_sign_args(&invocation.args)?;
    if args.list_certificates {
        let target = args.store_target()?.ok_or_else(|| {
            MpdfuError::usage(
                "--list-certificates needs --keystore <DIR> --keystore-passphrase <PW>",
            )
        })?;
        let certificates = list_certificates(&target.dir, &target.passphrase)?;
        let data = serde_json::to_value(&certificates).map_err(|err| {
            MpdfuError::internal(format!("could not serialise the certificate list: {err}"))
        })?;
        let detail = certificates
            .iter()
            .map(|info| {
                format!(
                    "{}: {} ({}, valid {} to {})",
                    info.label, info.subject, info.key_algorithm, info.not_before, info.not_after
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(CommandOutcome::new(format!(
            "{} certificate(s) in the key store",
            certificates.len()
        ))
        .detail(detail)
        .data(data));
    }
    if let Some(label) = &args.export_certificate {
        let target = args.store_target()?.ok_or_else(|| {
            MpdfuError::usage(
                "--export-certificate needs --keystore <DIR> --keystore-passphrase <PW>",
            )
        })?;
        let out = args
            .out
            .clone()
            .ok_or_else(|| MpdfuError::usage("--export-certificate writes PEM to --out <PATH>"))?;
        let material = crate::certificate::CertificateStore::new(&target.dir, &target.passphrase)
            .load(label)?;
        let mut text = String::new();
        for certificate in &material.chain {
            text.push_str(
                &certificate
                    .to_pem(der::pem::LineEnding::LF)
                    .map_err(|err| {
                        MpdfuError::internal(format!("could not encode the certificate: {err}"))
                    })?,
            );
        }
        let write = invocation.context.write_output(&out, text.as_bytes())?;
        let info = material.info();
        return Ok(CommandOutcome::new(format!(
            "exported the certificate chain for '{label}' to '{}'",
            out.display()
        ))
        .outputs(vec![out.clone()])
        .data(serde_json::json!({
            "operation": "export-certificate",
            "label": label,
            "output": out.display().to_string(),
            "written": matches!(write, mpdfu_runtime::command::WriteOutcome::Written),
            "certificates": material.chain.len(),
            "subject": info.subject,
            "sha256_fingerprint": info.sha256_fingerprint,
        })));
    }
    let input = args
        .input
        .clone()
        .ok_or_else(|| MpdfuError::usage("'sign' needs an input document"))?;
    let request = SignRequest {
        input,
        output: args.out.clone(),
        credential: args.credential()?,
        field_name: args.field.clone(),
        page: args.page,
        visible: args.visible,
        rect: args.rect,
        name: args.name.clone(),
        reason: args.reason.clone(),
        location: args.location.clone(),
        label: args.label.clone(),
        image: args.image.clone(),
        signing_time: None,
    };
    execute_signing_request(
        &SigningRequest::Sign(request),
        &invocation.context,
        &mut NoopObserver,
    )
}

/// Parsed arguments of `verify`.
struct VerifyArgs {
    input: PathBuf,
    trust: Vec<PathBuf>,
    revocation: Option<PathBuf>,
}

fn parse_verify_args(tokens: &[String]) -> Result<VerifyArgs> {
    let mut input: Option<PathBuf> = None;
    let mut trust = Vec::new();
    let mut revocation = None;
    let mut positional_only = false;
    let mut index = 0_usize;
    while let Some(token) = tokens.get(index) {
        if positional_only {
            set_verify_input(&mut input, token)?;
            index += 1;
            continue;
        }
        if token == "--" {
            positional_only = true;
            index += 1;
            continue;
        }
        let (flag, inline) = split_flag(token);
        match flag {
            "--trust" => trust.push(PathBuf::from(take_value(
                inline,
                tokens,
                &mut index,
                flag,
                Verb::Verify,
            )?)),
            "--revocation" => {
                revocation = Some(PathBuf::from(take_value(
                    inline,
                    tokens,
                    &mut index,
                    flag,
                    Verb::Verify,
                )?));
            }
            _ if flag.starts_with('-') && flag != "-" => {
                return Err(unknown_option(flag, Verb::Verify));
            }
            _ => set_verify_input(&mut input, token)?,
        }
        index += 1;
    }
    Ok(VerifyArgs {
        input: input.ok_or_else(|| {
            MpdfuError::usage("'verify' needs an input document (run 'mpdfu verify --help')")
        })?,
        trust,
        revocation,
    })
}

fn set_verify_input(input: &mut Option<PathBuf>, token: &str) -> Result<()> {
    if input.is_some() {
        return Err(MpdfuError::usage(
            "'verify' takes exactly one input document",
        ));
    }
    *input = Some(PathBuf::from(token));
    Ok(())
}

fn verify(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_verify_args(&invocation.args)?;
    execute_signing_request(
        &SigningRequest::Verify(VerifyRequest {
            input: args.input,
            trust: args.trust,
            revocation: args.revocation,
        }),
        &invocation.context,
        &mut NoopObserver,
    )
}

/// Parsed arguments of `clear`.
struct ClearArgs {
    input: PathBuf,
    out: Option<PathBuf>,
    selection: mpdfu_engine::SignatureSelection,
}

fn parse_clear_args(tokens: &[String]) -> Result<ClearArgs> {
    let mut input: Option<PathBuf> = None;
    let mut out = None;
    let mut all = false;
    let mut signatures: Vec<String> = Vec::new();
    let mut positional_only = false;
    let mut index = 0_usize;
    while let Some(token) = tokens.get(index) {
        if positional_only {
            set_clear_input(&mut input, token)?;
            index += 1;
            continue;
        }
        if token == "--" {
            positional_only = true;
            index += 1;
            continue;
        }
        let (flag, inline) = split_flag(token);
        match flag {
            "--out" => {
                out = Some(PathBuf::from(take_value(
                    inline,
                    tokens,
                    &mut index,
                    flag,
                    Verb::Clear,
                )?));
            }
            "--all" => all = true,
            "--signature" => signatures
                .push(take_value(inline, tokens, &mut index, flag, Verb::Clear)?.to_owned()),
            _ if flag.starts_with('-') && flag != "-" => {
                return Err(unknown_option(flag, Verb::Clear));
            }
            _ => set_clear_input(&mut input, token)?,
        }
        index += 1;
    }
    if all && !signatures.is_empty() {
        return Err(MpdfuError::usage(
            "--all clears every signature; do not combine it with --signature",
        ));
    }
    let selection = if all {
        mpdfu_engine::SignatureSelection::All
    } else if !signatures.is_empty() {
        let mut indices = Vec::new();
        let mut names = Vec::new();
        for signature in signatures {
            match signature.parse::<usize>() {
                Ok(index) => indices.push(index),
                Err(_) => names.push(signature),
            }
        }
        if names.is_empty() {
            mpdfu_engine::SignatureSelection::Indices(indices)
        } else if indices.is_empty() {
            mpdfu_engine::SignatureSelection::Names(names)
        } else {
            return Err(MpdfuError::usage(
                "--signature takes indexes or names, not both in one run",
            ));
        }
    } else {
        return Err(MpdfuError::usage(
            "choose signatures to clear: --all or --signature <INDEX|NAME>",
        ));
    };
    Ok(ClearArgs {
        input: input.ok_or_else(|| {
            MpdfuError::usage("'clear' needs an input document (run 'mpdfu clear --help')")
        })?,
        out,
        selection,
    })
}

fn set_clear_input(input: &mut Option<PathBuf>, token: &str) -> Result<()> {
    if input.is_some() {
        return Err(MpdfuError::usage(
            "'clear' takes exactly one input document",
        ));
    }
    *input = Some(PathBuf::from(token));
    Ok(())
}

fn clear(invocation: &CommandInvocation) -> Result<CommandOutcome> {
    let args = parse_clear_args(&invocation.args)?;
    execute_signing_request(
        &SigningRequest::Clear(ClearRequest {
            input: args.input,
            output: args.out,
            selection: args.selection,
            confirmed: invocation.context.yes,
        }),
        &invocation.context,
        &mut NoopObserver,
    )
}

/// Handler table for this domain's verbs, aggregated by the CLI frontend.
pub const HANDLERS: &[VerbHandler] = &[
    VerbHandler {
        verb: "encrypt",
        usage: ENCRYPT_USAGE,
        handler: dispatch,
    },
    VerbHandler {
        verb: "decrypt",
        usage: DECRYPT_USAGE,
        handler: dispatch,
    },
    VerbHandler {
        verb: "permissions",
        usage: PERMISSIONS_USAGE,
        handler: dispatch,
    },
    VerbHandler {
        verb: "sign",
        usage: "<INPUT> (--pkcs12 <FILE> [--pkcs12-password <PW>] | --cert <PEM> --key <PEM> \
                [--key-password <PW>] | --keystore <DIR> --keystore-passphrase <PW> \
                (--cert-label <LABEL> | --generate-self-signed [SUBJECT FLAGS])) \
                [--field <NAME>] [--visible [--page <N>] [--rect X,Y,W,H] [--image <FILE>] \
                [--label <TEXT>] | --invisible] [--reason <TEXT>] [--location <TEXT>] \
                [--name <TEXT>] [--out <PATH>] \
                | --keystore <DIR> --keystore-passphrase <PW> \
                (--list-certificates | --export-certificate <LABEL> --out <PEM>)",
        handler: dispatch,
    },
    VerbHandler {
        verb: "verify",
        usage: "<INPUT> [--trust <PEM>]... [--revocation <JSON>]",
        handler: dispatch,
    },
    VerbHandler {
        verb: "clear",
        usage: "<INPUT> (--all | --signature <INDEX|NAME>)... --yes [--out <PATH>]",
        handler: dispatch,
    },
];

#[cfg(test)]
mod tests {
    use super::{HANDLERS, Verb, parse_args, parse_clear_args, parse_sign_args, parse_verify_args};
    use mpdfu_engine::Permission;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn expect_err(result: mpdfu_runtime::Result<super::Args>) -> mpdfu_runtime::MpdfuError {
        match result {
            Ok(_) => mpdfu_runtime::MpdfuError::internal("parsing unexpectedly succeeded"),
            Err(err) => err,
        }
    }

    #[test]
    fn handlers_cover_the_security_verbs() {
        let verbs: Vec<&str> = HANDLERS.iter().map(|handler| handler.verb).collect();
        assert_eq!(
            verbs,
            vec![
                "encrypt",
                "decrypt",
                "permissions",
                "sign",
                "verify",
                "clear"
            ]
        );
    }

    #[test]
    fn parses_passwords_and_permissions() -> TestResult<()> {
        let parsed = parse_args(
            &args(&[
                "in.pdf",
                "--out",
                "out.pdf",
                "--user-password",
                "u",
                "--owner-password=o",
                "--deny-copy",
                "--allow-extract",
            ]),
            Verb::Encrypt,
        );
        // --deny-copy and --allow-extract target the same permission.
        assert!(parsed.is_err());
        let parsed = parse_args(
            &args(&[
                "in.pdf",
                "--out=out.pdf",
                "--user-password",
                "u",
                "--owner-password=o",
                "--deny-copy",
                "--allow-print",
            ]),
            Verb::Encrypt,
        )?;
        assert_eq!(parsed.input, std::path::PathBuf::from("in.pdf"));
        assert_eq!(parsed.out, Some(std::path::PathBuf::from("out.pdf")));
        assert!(parsed.user_password.is_some());
        assert!(parsed.owner_password.is_some());
        let applied = parsed.permissions.apply(mpdfu_engine::PermissionSet::all());
        assert!(!applied.allows(Permission::Copy));
        assert!(applied.allows(Permission::Print));
        Ok(())
    }

    #[test]
    fn empty_password_value_is_explicit() -> TestResult<()> {
        let parsed = parse_args(&args(&["in.pdf", "--user-password="]), Verb::Encrypt)?;
        let secret = parsed.user_password.ok_or("password present")?;
        assert!(secret.expose().is_empty());
        Ok(())
    }

    #[test]
    fn positional_after_terminator_may_look_like_a_flag() -> TestResult<()> {
        let parsed = parse_args(&args(&["--", "--weird-name.pdf"]), Verb::Decrypt)?;
        assert_eq!(parsed.input, std::path::PathBuf::from("--weird-name.pdf"));
        Ok(())
    }

    #[test]
    fn errors_name_the_flag_but_never_the_value() {
        let err = expect_err(parse_args(
            &args(&["in.pdf", "--user-password", "sentinel-secret", "--nope"]),
            Verb::Encrypt,
        ));
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--nope"));
        assert!(!err.to_string().contains("sentinel-secret"));
        let err = expect_err(parse_args(
            &args(&["in.pdf", "--user-password"]),
            Verb::Encrypt,
        ));
        assert!(err.to_string().contains("--user-password"));
    }

    #[test]
    fn decrypt_rejects_password_and_permission_flags() {
        for token in ["--user-password", "--owner-password", "--deny-copy"] {
            let err = expect_err(parse_args(&args(&["in.pdf", token]), Verb::Decrypt));
            assert_eq!(err.exit_code(), 2, "{token}");
            assert!(!err.to_string().contains("sentinel"));
        }
    }

    #[test]
    fn input_is_required_and_singular() {
        assert!(parse_args(&args(&[]), Verb::Encrypt).is_err());
        assert!(parse_args(&args(&["a.pdf", "b.pdf"]), Verb::Encrypt).is_err());
    }

    #[test]
    fn sign_parses_certificate_sources_and_placement() -> TestResult<()> {
        let parsed = parse_sign_args(&args(&[
            "in.pdf",
            "--pkcs12",
            "id.p12",
            "--pkcs12-password",
            "p12-secret",
            "--visible",
            "--page",
            "2",
            "--rect",
            "10,20,100,50",
            "--reason",
            "approved",
        ]))?;
        assert_eq!(
            parsed.input.as_deref(),
            Some(std::path::Path::new("in.pdf"))
        );
        assert!(parsed.visible);
        assert_eq!(parsed.page, 2);
        let rect = parsed.rect.ok_or("rect")?;
        assert_eq!(
            (rect.x1, rect.y1, rect.x2, rect.y2),
            (10.0, 20.0, 110.0, 70.0)
        );
        assert!(parsed.credential().is_ok());

        // --rect implies a visible signature; --invisible conflicts with it.
        let parsed = parse_sign_args(&args(&[
            "in.pdf",
            "--keystore",
            "keys",
            "--keystore-passphrase",
            "store-secret",
            "--cert-label",
            "signer",
            "--rect",
            "0,0,10,10",
        ]))?;
        assert!(parsed.visible);
        let err = expect_err_generic(parse_sign_args(&args(&[
            "in.pdf",
            "--keystore",
            "keys",
            "--keystore-passphrase",
            "store-secret",
            "--cert-label",
            "signer",
            "--rect",
            "0,0,10,10",
            "--invisible",
        ])));
        assert_eq!(err.exit_code(), 2);
        Ok(())
    }

    #[test]
    fn sign_generation_requires_a_key_store() -> TestResult<()> {
        let parsed = parse_sign_args(&args(&[
            "in.pdf",
            "--generate-self-signed",
            "--subject-cn",
            "Signer",
        ]))?;
        let err = expect_err_generic(parsed.credential());
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--keystore"));
        Ok(())
    }

    #[test]
    fn sign_errors_never_echo_secret_values() {
        let err = expect_err_generic(parse_sign_args(&args(&[
            "in.pdf",
            "--pkcs12",
            "id.p12",
            "--pkcs12-password",
            "sentinel-p12-secret",
            "--nope",
        ])));
        assert_eq!(err.exit_code(), 2);
        assert!(!err.to_string().contains("sentinel-p12-secret"));
    }

    #[test]
    fn verify_parses_repeated_trust() -> TestResult<()> {
        let parsed = parse_verify_args(&args(&[
            "in.pdf",
            "--trust",
            "a.pem",
            "--trust=b.pem",
            "--revocation",
            "revoked.json",
        ]))?;
        assert_eq!(
            parsed.trust,
            vec![
                std::path::PathBuf::from("a.pem"),
                std::path::PathBuf::from("b.pem")
            ]
        );
        assert_eq!(
            parsed.revocation,
            Some(std::path::PathBuf::from("revoked.json"))
        );
        assert!(parse_verify_args(&args(&[])).is_err());
        Ok(())
    }

    #[test]
    fn clear_requires_a_selection_and_rejects_mixed_modes() -> TestResult<()> {
        assert!(parse_clear_args(&args(&["in.pdf"])).is_err());
        let all = parse_clear_args(&args(&["in.pdf", "--all"]))?;
        assert_eq!(all.selection, mpdfu_engine::SignatureSelection::All);
        let by_index =
            parse_clear_args(&args(&["in.pdf", "--signature", "0", "--signature", "2"]))?;
        assert_eq!(
            by_index.selection,
            mpdfu_engine::SignatureSelection::Indices(vec![0, 2])
        );
        let mixed = parse_clear_args(&args(&[
            "in.pdf",
            "--signature",
            "0",
            "--signature",
            "name",
        ]));
        assert!(mixed.is_err(), "indexes and names cannot be mixed");
        let both = parse_clear_args(&args(&["in.pdf", "--all", "--signature", "0"]));
        assert!(both.is_err(), "--all conflicts with --signature");
        Ok(())
    }

    fn expect_err_generic<T>(result: mpdfu_runtime::Result<T>) -> mpdfu_runtime::MpdfuError {
        match result {
            Ok(_) => mpdfu_runtime::MpdfuError::internal("operation unexpectedly succeeded"),
            Err(err) => err,
        }
    }
}
