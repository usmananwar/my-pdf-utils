//! Shared test support: generated fixtures (reusing the engine test
//! builder), fixture specs, and a structural JSON Schema validator.
//!
//! The validator implements the schema subset used by the committed
//! schemas (`type`, `const`, `enum`, `required`, `properties`,
//! `items`, `additionalProperties`, `minimum`/`maximum`, `minLength`,
//! `$ref` into `$defs`, and `anyOf`) and reports every violation with
//! its instance path, so schema regressions fail loudly. Fixtures are
//! generated locally at test time; no binary fixtures are committed.

#![allow(missing_docs)]

use std::path::Path;

use serde_json::Value;

#[path = "../../../mpdfu-engine/tests/common/mod.rs"]
pub mod engine_fixtures;

pub use engine_fixtures::{
    DocSpec, EncryptKind, PageSpec, TestResult, build_bytes, build_document, encrypt_bytes,
    write_in,
};

/// Passwords used by the encrypted fixtures in these tests.
pub const FIXTURE_USER_PASSWORD: &str = "user-secret-value";
/// Owner password for the encrypted fixtures.
pub const FIXTURE_OWNER_PASSWORD: &str = "owner-secret-value";
/// A password that does not open the encrypted fixtures.
pub const FIXTURE_WRONG_PASSWORD: &str = "not-the-password";

/// The rich ground-truth fixture: three pages with distinct geometry,
/// outlines, annotations, a form field, an attachment, and a signature.
pub fn rich_spec() -> DocSpec {
    DocSpec {
        version: "1.7".to_owned(),
        title: "Rich Fixture".to_owned(),
        pages: vec![
            PageSpec::new("First page").sized(612.0, 792.0),
            PageSpec::new("Second page")
                .sized(500.0, 700.0)
                .rotated(90)
                .cropped([0.0, 0.0, 250.0, 700.0]),
            PageSpec::new("Third page").sized(400.0, 400.0).with_image(),
        ],
        outlines: vec![
            ("Chapter 1".to_owned(), 1, 1),
            ("Section 1.1".to_owned(), 2, 2),
            ("Chapter 2".to_owned(), 1, 3),
        ],
        annotations: true,
        form: true,
        attachment: true,
        tagged: true,
        signature: true,
    }
}

/// Write the rich fixture into `dir` as `rich.pdf`.
pub fn write_rich_fixture(dir: &Path) -> TestResult<std::path::PathBuf> {
    let bytes = build_bytes(&rich_spec())?;
    write_in(dir, "rich.pdf", &bytes)
}

/// Build an AES-128 encrypted two-page fixture (user/owner passwords
/// are the `FIXTURE_*` constants above).
pub fn encrypted_fixture_bytes() -> TestResult<Vec<u8>> {
    let spec = DocSpec {
        title: "Protected Fixture".to_owned(),
        pages: vec![
            PageSpec::new("secret page one"),
            PageSpec::new("secret page two"),
        ],
        ..DocSpec::default()
    };
    let mut doc = build_document(&spec)?;
    encrypt_bytes(
        &mut doc,
        EncryptKind::Aes128,
        FIXTURE_OWNER_PASSWORD,
        FIXTURE_USER_PASSWORD,
    )
}

/// Write the encrypted fixture into `dir` as `encrypted.pdf`.
pub fn write_encrypted_fixture(dir: &Path) -> TestResult<std::path::PathBuf> {
    let bytes = encrypted_fixture_bytes()?;
    write_in(dir, "encrypted.pdf", &bytes)
}

/// Load and parse a JSON file.
pub fn load_json(path: &Path) -> TestResult<Value> {
    let text = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&text)?)
}

/// Validate `instance` against `schema`, collecting every violation.
pub fn validate_against_schema(schema: &Value, instance: &Value) -> TestResult<()> {
    let mut errors: Vec<String> = Vec::new();
    validate_inner(schema, schema, instance, "$", &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}

fn type_matches(expected: &str, instance: &Value) -> bool {
    match expected {
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "boolean" => instance.is_boolean(),
        "integer" => instance.is_i64() || instance.is_u64(),
        "number" => instance.is_number(),
        "null" => instance.is_null(),
        _ => false,
    }
}

fn resolve_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    // Only local fragment refs such as "#/$defs/error" are used.
    let pointer = reference.strip_prefix('#')?;
    let mut current = root;
    for part in pointer.split('/').filter(|part| !part.is_empty()) {
        current = current.get(part)?;
    }
    Some(current)
}

#[allow(
    clippy::too_many_lines,
    reason = "linear recursive schema walker over the supported keyword subset"
)]
fn validate_inner(
    root: &Value,
    schema: &Value,
    instance: &Value,
    path: &str,
    errors: &mut Vec<String>,
) {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        match resolve_ref(root, reference) {
            Some(target) => validate_inner(root, target, instance, path, errors),
            None => errors.push(format!("{path}: unresolved $ref {reference}")),
        }
        return;
    }
    if let Some(any_of) = schema.get("anyOf").and_then(Value::as_array) {
        let matched = any_of.iter().any(|subschema| {
            let mut inner_errors: Vec<String> = Vec::new();
            validate_inner(root, subschema, instance, path, &mut inner_errors);
            inner_errors.is_empty()
        });
        if !matched {
            errors.push(format!("{path}: does not match any anyOf schema"));
        }
        return;
    }
    if let Some(expected) = schema.get("const") {
        if instance != expected {
            errors.push(format!("{path}: expected const {expected}, got {instance}"));
        }
        return;
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        if !options.iter().any(|option| option == instance) {
            errors.push(format!("{path}: {instance} is not an allowed enum value"));
        }
    }
    if let Some(type_spec) = schema.get("type") {
        let matches = match type_spec {
            Value::String(name) => type_matches(name, instance),
            Value::Array(names) => names
                .iter()
                .filter_map(Value::as_str)
                .any(|name| type_matches(name, instance)),
            _ => false,
        };
        if !matches {
            errors.push(format!("{path}: expected type {type_spec}, got {instance}"));
            return;
        }
    }
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64) {
        if let Some(number) = instance.as_f64() {
            if number < minimum {
                errors.push(format!("{path}: {number} is below minimum {minimum}"));
            }
        }
    }
    if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64) {
        if let Some(number) = instance.as_f64() {
            if number > maximum {
                errors.push(format!("{path}: {number} is above maximum {maximum}"));
            }
        }
    }
    if let (Some(text), Some(min_length)) = (
        instance.as_str(),
        schema.get("minLength").and_then(Value::as_u64),
    ) {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "test schema lengths are small"
        )]
        let min_length = min_length as usize;
        if text.chars().count() < min_length {
            errors.push(format!(
                "{path}: string shorter than minLength {min_length}"
            ));
        }
    }
    if let Some(object) = instance.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for name in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(name) {
                    errors.push(format!("{path}: missing required property '{name}'"));
                }
            }
        }
        let empty = serde_json::Map::new();
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        for (key, value) in object {
            let child_path = format!("{path}.{key}");
            match properties.get(key) {
                Some(subschema) => validate_inner(root, subschema, value, &child_path, errors),
                None => match schema.get("additionalProperties") {
                    Some(Value::Bool(false)) => {
                        errors.push(format!("{child_path}: additional property not allowed"));
                    }
                    Some(extra_schema) if !extra_schema.is_boolean() => {
                        validate_inner(root, extra_schema, value, &child_path, errors);
                    }
                    _ => {}
                },
            }
        }
    }
    if let (Some(items), Some(item_schema)) = (instance.as_array(), schema.get("items")) {
        for (index, item) in items.iter().enumerate() {
            validate_inner(root, item_schema, item, &format!("{path}[{index}]"), errors);
        }
    }
}
