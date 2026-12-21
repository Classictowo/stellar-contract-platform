//! Keeps the API error catalog and all SDK code lists in sync.
//!
//! This test is offline and dependency-free: it reads the checked-in SDK
//! sources directly, so it does not need Node.js, Python, Go, or a running API
//! server.

use std::collections::{BTreeMap, BTreeSet};

use observatory_api::ERROR_CATALOG;

const TS_ERRORS_SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../sdks/typescript/src/errors.ts"
));

const RUST_CLIENT_SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../observatory-client/src/lib.rs"
));

const PYTHON_ERRORS_SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../sdks/python/src/observatory_client/errors.py"
));

const GO_CLIENT_SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../sdks/go/client.go"
));

fn extract_quoted_strings(section: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut chars = section.chars();
    while let Some(character) = chars.next() {
        if character != '"' {
            continue;
        }
        let mut value = String::new();
        while let Some(next) = chars.next() {
            match next {
                '"' => break,
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        value.push(escaped);
                    }
                }
                other => value.push(other),
            }
        }
        strings.push(value);
    }
    strings
}

fn block_after<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .map(|index| index + marker.len())
        .unwrap_or_else(|| panic!("source marker not found: {marker}"));
    let rest = &source[start..];
    let mut depth = 1usize;
    for (index, character) in rest.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &rest[..index];
                }
            }
            _ => {}
        }
    }
    panic!("block is not closed: {marker}");
}

fn block_after_opening_brace<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .map(|index| index + marker.len())
        .unwrap_or_else(|| panic!("source marker not found: {marker}"));
    let rest = &source[start..];
    let open = rest
        .find('{')
        .unwrap_or_else(|| panic!("opening brace not found after: {marker}"));
    let body = &rest[open + 1..];
    let mut depth = 1usize;
    for (index, character) in body.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &body[..index];
                }
            }
            _ => {}
        }
    }
    panic!("block is not closed: {marker}");
}

fn parse_typescript_error_codes(source: &str) -> Vec<String> {
    let marker = "export const API_ERROR_CODES = [";
    let start = source
        .find(marker)
        .map(|index| index + marker.len())
        .expect("TypeScript API_ERROR_CODES array is missing");
    let rest = &source[start..];
    let end = rest
        .find(']')
        .expect("TypeScript API_ERROR_CODES array is not closed");
    extract_quoted_strings(&rest[..end])
}

fn parse_python_error_codes(source: &str) -> Vec<String> {
    let mut constants = BTreeMap::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let Some((name, value)) = trimmed.split_once(" = ") else {
            continue;
        };
        let name = name.trim();
        let is_constant_name = !name.is_empty()
            && name
                .chars()
                .all(|character| character.is_ascii_uppercase() || character == '_');
        if is_constant_name && value.trim().starts_with('"') {
            if let Some(wire) = extract_quoted_strings(value).first() {
                constants.insert(name.to_string(), wire.clone());
            }
        }
    }
    let block = block_after_opening_brace(source, "KNOWN_ERROR_CODES = frozenset(");
    let mut codes = Vec::new();
    for token in
        block.split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
    {
        if token.is_empty() {
            continue;
        }
        let wire = constants
            .get(token)
            .unwrap_or_else(|| panic!("Python error code constant not found: {token}"));
        codes.push(wire.clone());
    }
    codes
}

fn parse_go_error_codes(source: &str) -> Vec<String> {
    let block = block_after(source, "var ErrorCodes = []string{");
    extract_quoted_strings(block)
}

fn parse_rust_enum_variants(source: &str) -> Vec<String> {
    let block = block_after(source, "pub enum ApiErrorCode {");
    block
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with("#["))
        .map(|line| {
            line.split([',', '('])
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .filter(|name| !name.is_empty())
        .collect()
}

fn parse_rust_as_str(source: &str) -> BTreeMap<String, String> {
    let block = block_after(source, "pub fn as_str(&self) -> &str {");
    let mut mapping = BTreeMap::new();
    for line in block.lines().map(str::trim) {
        let Some(rest) = line.strip_prefix("ApiErrorCode::") else {
            continue;
        };
        let Some((variant, arm)) = rest.split_once(" => ") else {
            continue;
        };
        let quoted = extract_quoted_strings(arm);
        if let Some(wire) = quoted.first() {
            mapping.insert(variant.trim().to_string(), wire.clone());
        }
    }
    mapping
}

fn parse_rust_from_code(source: &str) -> BTreeMap<String, String> {
    let block = block_after(source, "pub fn from_code(code: &str) -> Self {");
    let mut mapping = BTreeMap::new();
    for line in block.lines().map(str::trim) {
        let quoted = extract_quoted_strings(line);
        let Some(wire) = quoted.first() else {
            continue;
        };
        let Some((_, arm)) = line.split_once(" => ") else {
            continue;
        };
        let Some(variant) = arm.trim().strip_prefix("ApiErrorCode::") else {
            continue;
        };
        mapping.insert(wire.clone(), variant.trim_end_matches(',').to_string());
    }
    mapping
}

fn compare_code_sets(expected: &BTreeSet<String>, actual: &BTreeSet<String>) -> Result<(), String> {
    let missing: Vec<_> = expected.difference(actual).cloned().collect();
    let extra: Vec<_> = actual.difference(expected).cloned().collect();
    if missing.is_empty() && extra.is_empty() {
        Ok(())
    } else {
        Err(format!("missing {missing:?}, unexpected {extra:?}"))
    }
}

fn catalog_codes() -> BTreeSet<String> {
    ERROR_CATALOG
        .iter()
        .map(|entry| entry.code.to_string())
        .collect()
}

fn unique_set(label: &str, codes: &[String]) -> BTreeSet<String> {
    let set: BTreeSet<String> = codes.iter().cloned().collect();
    assert_eq!(codes.len(), set.len(), "{label} contains duplicates");
    set
}

#[test]
fn error_catalog_matches_all_sdk_code_lists() {
    let catalog = catalog_codes();

    let ts_codes = parse_typescript_error_codes(TS_ERRORS_SOURCE);
    let ts_set = unique_set("TypeScript API_ERROR_CODES", &ts_codes);
    compare_code_sets(&catalog, &ts_set)
        .unwrap_or_else(|drift| panic!("TypeScript SDK error codes drifted from catalog: {drift}"));

    let python_codes = parse_python_error_codes(PYTHON_ERRORS_SOURCE);
    let python_set = unique_set("Python KNOWN_ERROR_CODES", &python_codes);
    compare_code_sets(&catalog, &python_set)
        .unwrap_or_else(|drift| panic!("Python SDK error codes drifted from catalog: {drift}"));

    let go_codes = parse_go_error_codes(GO_CLIENT_SOURCE);
    let go_set = unique_set("Go ErrorCodes", &go_codes);
    compare_code_sets(&catalog, &go_set)
        .unwrap_or_else(|drift| panic!("Go SDK error codes drifted from catalog: {drift}"));

    let as_str = parse_rust_as_str(RUST_CLIENT_SOURCE);
    let as_str_set: BTreeSet<String> = as_str.values().cloned().collect();
    assert_eq!(
        as_str.len(),
        as_str_set.len(),
        "Rust ApiErrorCode::as_str reuses a wire code"
    );
    compare_code_sets(&catalog, &as_str_set)
        .unwrap_or_else(|drift| panic!("Rust SDK error codes drifted from catalog: {drift}"));

    let mut enum_variants = unique_set(
        "Rust ApiErrorCode enum",
        &parse_rust_enum_variants(RUST_CLIENT_SOURCE),
    );
    assert!(
        enum_variants.remove("Other"),
        "Rust ApiErrorCode enum must keep the Other catch-all variant"
    );
    let expected_variants: BTreeSet<String> = as_str.keys().cloned().collect();
    compare_code_sets(&expected_variants, &enum_variants)
        .unwrap_or_else(|drift| panic!("Rust ApiErrorCode enum variants drifted: {drift}"));

    let from_code = parse_rust_from_code(RUST_CLIENT_SOURCE);
    let from_code_set: BTreeSet<String> = from_code.keys().cloned().collect();
    assert_eq!(
        from_code.len(),
        from_code_set.len(),
        "Rust ApiErrorCode::from_code reuses an arm"
    );
    compare_code_sets(&catalog, &from_code_set)
        .unwrap_or_else(|drift| panic!("Rust from_code arms drifted from catalog: {drift}"));

    for (wire, variant) in &from_code {
        assert_ne!(
            variant, "Other",
            "Rust wire code {wire} maps to the Other catch-all"
        );
        let mapped_wire = as_str
            .get(variant)
            .unwrap_or_else(|| panic!("Rust variant {variant} has no as_str arm"));
        assert_eq!(
            mapped_wire, wire,
            "Rust variant {variant} does not round-trip from_code/as_str"
        );
    }
}

#[test]
fn drift_helper_detects_missing_and_extra_codes() {
    let set = |codes: &[&str]| -> BTreeSet<String> {
        codes.iter().map(|code| (*code).to_string()).collect()
    };

    assert!(compare_code_sets(&set(&["a", "b"]), &set(&["b", "a"])).is_ok());

    let missing = compare_code_sets(&set(&["a", "b"]), &set(&["a"])).unwrap_err();
    assert!(missing.contains("missing"), "{missing}");
    assert!(missing.contains("\"b\""), "{missing}");

    let extra = compare_code_sets(&set(&["a"]), &set(&["a", "b"])).unwrap_err();
    assert!(extra.contains("unexpected"), "{extra}");
    assert!(extra.contains("\"b\""), "{extra}");
}

#[test]
fn drift_helper_detects_synthetic_sdk_gap() {
    let catalog = set_of(&["bad_request", "not_acceptable"]);
    let without_new_code = set_of(&["bad_request"]);
    let error = compare_code_sets(&catalog, &without_new_code).unwrap_err();
    assert!(error.contains("not_acceptable"), "{error}");
}

fn set_of(codes: &[&str]) -> BTreeSet<String> {
    codes.iter().map(|code| (*code).to_string()).collect()
}

#[test]
fn synthetic_catalog_code_is_reported_missing_for_each_sdk() {
    let catalog = set_of(&["bad_request", "key_expired", "synthetic_new_code"]);
    let sdks: Vec<(&str, BTreeSet<String>)> = vec![
        (
            "TypeScript",
            unique_set(
                "TypeScript",
                &parse_typescript_error_codes(TS_ERRORS_SOURCE),
            ),
        ),
        (
            "Python",
            unique_set("Python", &parse_python_error_codes(PYTHON_ERRORS_SOURCE)),
        ),
        (
            "Go",
            unique_set("Go", &parse_go_error_codes(GO_CLIENT_SOURCE)),
        ),
        (
            "Rust",
            parse_rust_as_str(RUST_CLIENT_SOURCE)
                .values()
                .cloned()
                .collect(),
        ),
    ];
    for (label, codes) in sdks {
        let error = compare_code_sets(&catalog, &codes).unwrap_err();
        assert!(
            error.contains("missing") && error.contains("synthetic_new_code"),
            "{label} did not report the synthetic gap: {error}"
        );
    }
}

#[test]
fn parsers_detect_removed_codes_in_source_variants() {
    let without = |source: &str, needle: &str| -> String {
        source
            .lines()
            .filter(|line| !line.contains(needle))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let ts = without(TS_ERRORS_SOURCE, "\"key_expired\",");
    assert!(!parse_typescript_error_codes(&ts).contains(&"key_expired".to_string()));

    let go = without(GO_CLIENT_SOURCE, "\"key_expired\",");
    assert!(!parse_go_error_codes(&go).contains(&"key_expired".to_string()));

    let python = without(PYTHON_ERRORS_SOURCE, "KEY_EXPIRED,");
    assert!(!parse_python_error_codes(&python).contains(&"key_expired".to_string()));
}
