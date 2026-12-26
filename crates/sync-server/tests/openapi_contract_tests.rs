//! Static API contract parity tests:
//! Axum router (`crates/sync-server/src/lib.rs`)
//! ↔ OpenAPI 3.1 (`docs/api/openapi.yaml`)
//! ↔ shared-protocol DTOs (`crates/shared-protocol/src/rest.rs`, `ws.rs`)
//! ↔ generated TypeScript (`apps/web/src/types/protocol.ts`).
//!
//! 100% non-database: these tests only read repository source files and never
//! touch PostgreSQL, Redis, or S3.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const HTTP_METHODS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "options", "head", "trace",
];

const HANDLER_LOCAL_SCHEMAS: [&str; 10] = [
    "HealthResponse",
    "MfaVerifyResponse",
    "WorkspaceMemberRecordDto",
    "BudgetOverrideResponse",
    "CreateSpatialAnnotationBody",
    "GuestShareLinkListItemDto",
    "CreatedGuestShareLinkResponse",
    "GuestAnnotationPosition",
    "CreateGuestAnnotationRequest",
    "ReleaseGateResponseDto",
];

const WS_TS_EXPORTED_TYPES: [&str; 9] = [
    "WsMessageType",
    "WsFrameHeader",
    "NodeLockProof",
    "ReplayFromSequence",
    "AcquireNodeLockRequest",
    "RenewNodeLockRequest",
    "ReleaseNodeLockRequest",
    "FrameAck",
    "WsEvent",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn read_repo_file(relative_path: &str) -> String {
    let path = repo_root().join(relative_path);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

// =============================================================================
// OpenAPI 3.1 YAML structure extractor (zero extra dependencies)
// =============================================================================

#[derive(Default)]
struct OpenApiSpec {
    version: String,
    paths: BTreeMap<String, BTreeSet<String>>,
    components: BTreeSet<String>,
    schemas: BTreeMap<String, SchemaInfo>,
    refs: Vec<String>,
}

#[derive(Default)]
struct SchemaInfo {
    properties: BTreeSet<String>,
    required: BTreeSet<String>,
    enum_values: Vec<String>,
}

fn parse_flow_sequence(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("expected YAML flow sequence, got: {trimmed}"));
    inner
        .split(',')
        .map(|part| {
            part.trim()
                .trim_matches(|c| c == '\'' || c == '"')
                .to_string()
        })
        .filter(|part| !part.is_empty())
        .collect()
}

fn parse_openapi(source: &str) -> OpenApiSpec {
    let mut spec = OpenApiSpec::default();
    let mut in_paths = false;
    let mut in_components = false;
    let mut component_section: Option<String> = None;
    let mut current_path: Option<String> = None;
    let mut current_schema: Option<String> = None;
    let mut in_properties = false;
    let mut in_required_block = false;

    for raw in source.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let ref_value = trimmed
            .strip_prefix("$ref:")
            .or_else(|| trimmed.strip_prefix("- $ref:"));
        if let Some(rest) = ref_value {
            let value = rest.trim().trim_matches(|c| c == '\'' || c == '"');
            let component = value
                .strip_prefix("#/components/")
                .unwrap_or_else(|| panic!("$ref must target #/components/, got: {value}"));
            spec.refs.push(component.to_string());
        }

        let indent = raw.len() - raw.trim_start().len();
        if indent == 0 {
            in_paths = false;
            in_components = false;
            component_section = None;
            current_path = None;
            current_schema = None;
            in_properties = false;
            in_required_block = false;

            if let Some(value) = trimmed.strip_prefix("openapi:") {
                spec.version = value.trim().to_string();
            } else if trimmed == "paths:" {
                in_paths = true;
            } else if trimmed == "components:" {
                in_components = true;
            }
            continue;
        }

        if in_paths {
            if indent == 2 {
                if let Some(path) = trimmed.strip_suffix(':') {
                    if path.starts_with('/') {
                        let path = path.to_string();
                        spec.paths.entry(path.clone()).or_default();
                        current_path = Some(path);
                    }
                }
            } else if indent == 4 {
                if let Some(method) = trimmed.strip_suffix(':') {
                    if HTTP_METHODS.contains(&method) {
                        let path = current_path
                            .as_deref()
                            .unwrap_or_else(|| panic!("operation {method} outside any path"));
                        spec.paths
                            .get_mut(path)
                            .expect("path inserted before operations")
                            .insert(method.to_ascii_uppercase());
                    }
                }
            }
            continue;
        }

        if !in_components {
            continue;
        }

        if indent == 2 {
            if let Some(section) = trimmed.strip_suffix(':') {
                component_section = Some(section.trim().to_string());
                current_schema = None;
                in_properties = false;
                in_required_block = false;
            }
            continue;
        }

        let section = component_section.as_deref().unwrap_or_default();
        if indent == 4 {
            if let Some(entry) = trimmed.strip_suffix(':') {
                let entry = entry.trim().to_string();
                spec.components.insert(format!("{section}/{entry}"));
                if section == "schemas" {
                    spec.schemas.entry(entry.clone()).or_default();
                    current_schema = Some(entry);
                } else {
                    current_schema = None;
                }
                in_properties = false;
                in_required_block = false;
            }
            continue;
        }

        let Some(schema_name) = current_schema.as_deref() else {
            continue;
        };
        if indent <= 6 {
            in_properties = false;
            in_required_block = false;
        }
        let schema = spec
            .schemas
            .get_mut(schema_name)
            .expect("schema entry inserted when declared");
        if indent == 6 {
            if trimmed == "properties:" {
                in_properties = true;
            } else if let Some(rest) = trimmed.strip_prefix("enum:") {
                schema.enum_values = parse_flow_sequence(rest);
            } else if let Some(rest) = trimmed.strip_prefix("required:") {
                let rest = rest.trim();
                if rest.starts_with('[') {
                    for item in parse_flow_sequence(rest) {
                        schema.required.insert(item);
                    }
                } else {
                    in_required_block = true;
                }
            }
        } else if indent == 8 {
            if in_required_block {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    schema.required.insert(
                        item.trim()
                            .trim_matches(|c| c == '\'' || c == '"')
                            .to_string(),
                    );
                }
            } else if in_properties {
                if let Some(key) = trimmed.split(':').next() {
                    let key = key.trim();
                    if !key.is_empty() {
                        schema.properties.insert(key.to_string());
                    }
                }
            }
        }
    }
    spec
}

fn validate_path_placeholders(path: &str) -> Result<Vec<String>, String> {
    let mut placeholders = Vec::new();
    let mut current: Option<String> = None;
    for ch in path.chars() {
        match ch {
            '{' => {
                if current.is_some() {
                    return Err(format!("nested '{{' in path {path}"));
                }
                current = Some(String::new());
            }
            '}' => {
                let Some(name) = current.take() else {
                    return Err(format!("unmatched '}}' in path {path}"));
                };
                if name.is_empty()
                    || !name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(format!("invalid placeholder '{{{name}}}' in path {path}"));
                }
                placeholders.push(name);
            }
            other => {
                if let Some(name) = current.as_mut() {
                    name.push(other);
                }
            }
        }
    }
    if let Some(name) = current {
        return Err(format!("unclosed placeholder '{{{name}}}' in path {path}"));
    }
    Ok(placeholders)
}

// =============================================================================
// Axum `.route("...", ...)` extractor
// =============================================================================

fn find_matching_paren(source: &str, open: usize) -> usize {
    let bytes = source.as_bytes();
    let mut depth: usize = 0;
    let mut index = open;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => {}
        }
        index += 1;
    }
    panic!("unbalanced parentheses starting at byte {open}");
}

fn extract_axum_methods(handler_expr: &str) -> BTreeSet<String> {
    let mut methods = BTreeSet::new();
    for (method, token) in [
        ("GET", "get("),
        ("POST", "post("),
        ("PUT", "put("),
        ("PATCH", "patch("),
        ("DELETE", "delete("),
    ] {
        let mut search_from = 0;
        while let Some(relative) = handler_expr[search_from..].find(token) {
            let position = search_from + relative;
            let boundary_ok = !matches!(
                handler_expr[..position].chars().next_back(),
                Some(previous) if previous.is_ascii_alphanumeric() || previous == '_'
            );
            if boundary_ok {
                methods.insert(method.to_string());
            }
            search_from = position + token.len();
        }
    }
    methods
}

fn parse_axum_routes(source: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut routes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (idx, _) in source.match_indices(".route(") {
        let open = idx + ".route".len();
        let close = find_matching_paren(source, open);
        let inner = source[open + 1..close].trim();
        let Some(rest) = inner.strip_prefix('"') else {
            panic!("unexpected .route first argument near byte {idx}: {inner}");
        };
        let Some(quote_end) = rest.find('"') else {
            panic!("unterminated route path near byte {idx}");
        };
        let path = rest[..quote_end].to_string();
        let after_path = rest[quote_end + 1..].trim();
        let handler_expr = after_path
            .strip_prefix(',')
            .unwrap_or_else(|| panic!("expected ',' after route path {path}: {after_path}"))
            .trim();
        let methods = extract_axum_methods(handler_expr);
        assert!(!methods.is_empty(), "no HTTP methods found for route {path}");
        routes.insert(path, methods);
    }
    routes
}

// =============================================================================
// shared-protocol Rust (`rest.rs` / `ws.rs`) extractor
// =============================================================================

struct RustVariant {
    name: String,
    fields: Vec<String>,
}

enum RustItemKind {
    Struct {
        fields: Vec<String>,
        optional_fields: BTreeSet<String>,
    },
    Enum {
        variants: Vec<RustVariant>,
        screaming_snake_case: bool,
    },
}

type RustItems = BTreeMap<String, RustItemKind>;

fn find_matching_brace(source: &str, open: usize) -> usize {
    let bytes = source.as_bytes();
    let mut depth: usize = 0;
    let mut index = open;
    let mut in_string = false;
    let mut in_line_comment = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_line_comment {
            if byte == b'\n' {
                in_line_comment = false;
            }
            index += 1;
            continue;
        }
        if in_string {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'/' && index + 1 < bytes.len() && bytes[index + 1] == b'/' {
            in_line_comment = true;
            index += 2;
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => {}
        }
        index += 1;
    }
    panic!("unbalanced braces starting at byte {open}");
}

fn preceding_attributes(source: &str, declaration_start: usize) -> String {
    let mut attrs = Vec::new();
    for line in source[..declaration_start].lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with("#[") || trimmed.starts_with("///") || trimmed.starts_with("//") {
            attrs.push(trimmed);
        } else {
            break;
        }
    }
    attrs.join("\n")
}

fn parse_struct_body(body: &str) -> (Vec<String>, BTreeSet<String>) {
    let mut fields = Vec::new();
    let mut optional_fields = BTreeSet::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("#[") {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("pub ") else {
            continue;
        };
        let Some((name, field_type)) = rest.split_once(':') else {
            continue;
        };
        let field = name.trim().to_string();
        if field.is_empty() {
            continue;
        }
        if field_type.contains("Option<") {
            optional_fields.insert(field.clone());
        }
        fields.push(field);
    }
    (fields, optional_fields)
}

fn parse_enum_body(body: &str) -> Vec<RustVariant> {
    let mut variants: Vec<RustVariant> = Vec::new();
    let mut brace_depth: usize = 0;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("#[") {
            continue;
        }
        let opens = trimmed.bytes().filter(|byte| *byte == b'{').count();
        let closes = trimmed.bytes().filter(|byte| *byte == b'}').count();
        if brace_depth == 0 {
            let name: String = trimmed
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                variants.push(RustVariant {
                    name,
                    fields: Vec::new(),
                });
            }
        } else if brace_depth == 1 {
            if let Some((field, _)) = trimmed.split_once(':') {
                let field_name = field.trim();
                if !field_name.is_empty()
                    && field_name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    if let Some(variant) = variants.last_mut() {
                        if !variant.fields.iter().any(|existing| existing == field_name) {
                            variant.fields.push(field_name.to_string());
                        }
                    }
                }
            }
        }
        brace_depth = brace_depth + opens - closes;
    }
    variants
}

fn parse_rust_items(source: &str) -> RustItems {
    let mut items = RustItems::new();
    for (prefix, is_enum) in [("pub struct ", false), ("pub enum ", true)] {
        for (idx, _) in source.match_indices(prefix) {
            let line_start = source[..idx].rfind('\n').map_or(0, |position| position + 1);
            if !source[line_start..idx].trim().is_empty() {
                continue;
            }
            let after_prefix = idx + prefix.len();
            let name_len = source[after_prefix..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .count();
            let name = &source[after_prefix..after_prefix + name_len];
            let remainder = &source[after_prefix + name_len..];
            let open = after_prefix
                + name_len
                + remainder
                    .find('{')
                    .unwrap_or_else(|| panic!("missing body for type {name}"));
            let close = find_matching_brace(source, open);
            let attributes = preceding_attributes(source, line_start);
            let body = &source[open + 1..close];
            let kind = if is_enum {
                RustItemKind::Enum {
                    variants: parse_enum_body(body),
                    screaming_snake_case: attributes
                        .contains("rename_all = \"SCREAMING_SNAKE_CASE\""),
                }
            } else {
                let (fields, optional_fields) = parse_struct_body(body);
                RustItemKind::Struct {
                    fields,
                    optional_fields,
                }
            };
            items.insert(name.to_string(), kind);
        }
    }
    items
}

fn to_screaming_snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut output = String::new();
    for (index, ch) in chars.iter().copied().enumerate() {
        if ch.is_ascii_uppercase() && index > 0 {
            let previous = chars[index - 1];
            let next_is_lowercase =
                matches!(chars.get(index + 1), Some(next) if next.is_ascii_lowercase());
            if previous.is_ascii_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_ascii_uppercase() && next_is_lowercase)
            {
                output.push('_');
            }
        }
        output.push(ch.to_ascii_uppercase());
    }
    output
}

// =============================================================================
// Generated TypeScript (`protocol.ts`) extractor
// =============================================================================

struct ProtocolTs {
    interfaces: BTreeMap<String, Vec<String>>,
    aliases: BTreeMap<String, String>,
    exported_names: BTreeSet<String>,
}

fn parse_ts_field_name(line: &str) -> Option<String> {
    let head = line.split(':').next()?.trim();
    let head = head.strip_suffix('?').unwrap_or(head).trim();
    if !head.is_empty()
        && head
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        Some(head.to_string())
    } else {
        None
    }
}

fn parse_protocol_ts(source: &str) -> ProtocolTs {
    let mut interfaces = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    let mut exported_names = BTreeSet::new();
    let mut lines = source.lines();

    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("export interface ") {
            let name = rest
                .split('{')
                .next()
                .unwrap_or(rest)
                .trim()
                .to_string();
            let mut fields = Vec::new();
            for inner in lines.by_ref() {
                if inner.starts_with('}') {
                    break;
                }
                let trimmed = inner.trim();
                if trimmed.is_empty()
                    || trimmed.starts_with("//")
                    || trimmed.starts_with("/*")
                    || trimmed.starts_with('*')
                {
                    continue;
                }
                if let Some(field) = parse_ts_field_name(trimmed) {
                    fields.push(field);
                }
            }
            exported_names.insert(name.clone());
            interfaces.insert(name, fields);
        } else if let Some(rest) = line.strip_prefix("export type ") {
            let Some((name, alias_body)) = rest.split_once(" = ") else {
                panic!("malformed export type line: {line}");
            };
            let alias_body = alias_body.trim_end_matches(';').trim().to_string();
            let name = name.trim().to_string();
            exported_names.insert(name.clone());
            aliases.insert(name, alias_body);
        }
    }

    ProtocolTs {
        interfaces,
        aliases,
        exported_names,
    }
}

fn extract_ts_string_literals(source: &str) -> Vec<String> {
    let mut values = Vec::new();
    let chars: Vec<char> = source.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '"' {
            index += 1;
            let mut value = String::new();
            while index < chars.len() && chars[index] != '"' {
                if chars[index] == '\\' && index + 1 < chars.len() {
                    value.push(chars[index + 1]);
                    index += 2;
                    continue;
                }
                value.push(chars[index]);
                index += 1;
            }
            values.push(value);
        }
        index += 1;
    }
    values
}

fn split_top_level_pipe(source: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth: usize = 0;
    let mut start = 0;
    for (index, ch) in source.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                parts.push(source[start..index].trim());
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(source[start..].trim());
    parts
}

fn parse_ts_ws_event(alias_body: &str) -> BTreeMap<String, Vec<String>> {
    let mut variants = BTreeMap::new();
    for part in split_top_level_pipe(alias_body) {
        let event_marker = "event: \"";
        let event_start = part
            .find(event_marker)
            .unwrap_or_else(|| panic!("malformed WsEvent union arm: {part}"))
            + event_marker.len();
        let event_end = part[event_start..]
            .find('"')
            .expect("unterminated WsEvent event name")
            + event_start;
        let event_name = part[event_start..event_end].to_string();

        let data_marker = "data: {";
        let data_start = part
            .find(data_marker)
            .unwrap_or_else(|| panic!("WsEvent arm {event_name} missing data object"))
            + data_marker.len();
        let data_close = part[data_start..]
            .find('}')
            .unwrap_or_else(|| panic!("WsEvent arm {event_name} missing closing brace"))
            + data_start;
        let mut fields = Vec::new();
        for entry in part[data_start..data_close].split(';') {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some((name, _)) = trimmed.split_once(':') else {
                panic!("malformed WsEvent field entry: {trimmed}");
            };
            let field = name.trim().trim_end_matches('?').to_string();
            if !field.is_empty() {
                fields.push(field);
            }
        }
        variants.insert(event_name, fields);
    }
    variants
}

fn assert_same_fields(context: &str, expected: &[String], actual: &[String]) {
    let expected_set: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
    let actual_set: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
    let missing: Vec<&str> = expected_set.difference(&actual_set).copied().collect();
    let extra: Vec<&str> = actual_set.difference(&expected_set).copied().collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "{context}: field drift (missing: {missing:?}, extra: {extra:?})"
    );
}

// =============================================================================
// Tests
// =============================================================================

#[test]
fn openapi_spec_declares_version_3_1_0_and_balanced_placeholders() {
    let spec = parse_openapi(&read_repo_file("docs/api/openapi.yaml"));
    assert_eq!(spec.version, "3.1.0");
    assert!(!spec.paths.is_empty(), "no OpenAPI paths parsed");

    let mut parameterized_paths = 0usize;
    for path in spec.paths.keys() {
        let placeholders = validate_path_placeholders(path)
            .unwrap_or_else(|error| panic!("{error}"));
        if !placeholders.is_empty() {
            parameterized_paths += 1;
        }
    }
    assert!(
        parameterized_paths > 0,
        "expected parameterized paths in OpenAPI spec"
    );
}

#[test]
fn openapi_component_refs_all_resolve() {
    let spec = parse_openapi(&read_repo_file("docs/api/openapi.yaml"));
    assert!(!spec.refs.is_empty(), "no OpenAPI $ref entries parsed");
    assert!(!spec.components.is_empty(), "no OpenAPI components parsed");

    let unresolved: BTreeSet<&str> = spec
        .refs
        .iter()
        .map(String::as_str)
        .filter(|reference| !spec.components.contains(*reference))
        .collect();
    assert!(
        unresolved.is_empty(),
        "unresolved OpenAPI $ref targets: {unresolved:?}"
    );
}

#[test]
fn axum_routes_match_openapi_paths_and_methods_one_to_one() {
    let axum_routes = parse_axum_routes(&read_repo_file("crates/sync-server/src/lib.rs"));
    let spec = parse_openapi(&read_repo_file("docs/api/openapi.yaml"));

    assert_eq!(
        axum_routes.get("/healthz"),
        Some(&BTreeSet::from(["GET".to_string()])),
        "route extractor failed to find GET /healthz"
    );
    assert!(
        axum_routes.len() >= 30,
        "implausibly few Axum routes parsed: {}",
        axum_routes.len()
    );

    for (path, methods) in &axum_routes {
        let documented = spec.paths.get(path).unwrap_or_else(|| {
            panic!("Axum route {path} is not documented in docs/api/openapi.yaml")
        });
        assert_eq!(
            methods, documented,
            "HTTP method mismatch for Axum route {path}"
        );
    }
    for (path, methods) in &spec.paths {
        let registered = axum_routes.get(path).unwrap_or_else(|| {
            panic!("OpenAPI path {path} is not registered in sync-server build_router")
        });
        assert_eq!(
            registered, methods,
            "OpenAPI method mismatch for path {path}"
        );
    }
    assert_eq!(axum_routes.len(), spec.paths.len());
}

#[test]
fn rest_protocol_types_match_openapi_schemas_without_drift() {
    let spec = parse_openapi(&read_repo_file("docs/api/openapi.yaml"));
    let rest_items = parse_rust_items(&read_repo_file("crates/shared-protocol/src/rest.rs"));
    assert!(
        rest_items.len() >= 80,
        "implausibly few rest.rs protocol types parsed: {}",
        rest_items.len()
    );

    for (name, item) in &rest_items {
        let schema = spec.schemas.get(name).unwrap_or_else(|| {
            panic!(
                "rest.rs type {name} is missing from docs/api/openapi.yaml components.schemas"
            )
        });
        match item {
            RustItemKind::Struct {
                fields,
                optional_fields,
            } => {
                let expected_properties: BTreeSet<String> = fields.iter().cloned().collect();
                let missing: Vec<&str> = expected_properties
                    .iter()
                    .map(String::as_str)
                    .filter(|field| !schema.properties.contains(*field))
                    .collect();

                // `ApproveReleaseRequest` intentionally documents the optional
                // handler-local `expected_branch_sequence` guard (inspected before
                // DTO deserialization; see client.ts `approveRelease` intersection).
                let allowed_extra: BTreeSet<&str> = if name.as_str() == "ApproveReleaseRequest" {
                    BTreeSet::from(["expected_branch_sequence"])
                } else {
                    BTreeSet::new()
                };
                let extra: Vec<&str> = schema
                    .properties
                    .iter()
                    .map(String::as_str)
                    .filter(|property| {
                        !expected_properties.contains(*property)
                            && !allowed_extra.contains(*property)
                    })
                    .collect();
                assert!(
                    missing.is_empty() && extra.is_empty(),
                    "OpenAPI schema {name} property drift (missing from OpenAPI: {missing:?}, unexpected in OpenAPI: {extra:?})"
                );
                if name.as_str() == "ApproveReleaseRequest" {
                    assert!(schema.properties.contains("expected_branch_sequence"));
                    assert!(!schema.required.contains("expected_branch_sequence"));
                }

                for field in fields {
                    if !optional_fields.contains(field) {
                        assert!(
                            schema.required.contains(field),
                            "OpenAPI schema {name} does not mark non-optional field {field} as required"
                        );
                    }
                }
                for required in &schema.required {
                    assert!(
                        expected_properties.contains(required),
                        "OpenAPI schema {name} requires phantom field {required} absent from rest.rs"
                    );
                }
            }
            RustItemKind::Enum {
                variants,
                screaming_snake_case,
            } => {
                let expected_values: Vec<String> = variants
                    .iter()
                    .map(|variant| {
                        if *screaming_snake_case {
                            to_screaming_snake_case(&variant.name)
                        } else {
                            variant.name.clone()
                        }
                    })
                    .collect();
                assert_eq!(
                    schema.enum_values, expected_values,
                    "OpenAPI enum drift for rest.rs enum {name}"
                );
            }
        }
    }

    let documented_dto_schemas: BTreeSet<String> = rest_items
        .keys()
        .cloned()
        .chain(
            HANDLER_LOCAL_SCHEMAS
                .iter()
                .map(|schema| (*schema).to_string()),
        )
        .collect();
    let drift: Vec<&str> = spec
        .schemas
        .keys()
        .map(String::as_str)
        .filter(|name| !documented_dto_schemas.contains(*name))
        .collect();
    assert!(
        drift.is_empty(),
        "OpenAPI schemas neither in rest.rs nor in documented handler-local allowlist: {drift:?}"
    );
}

#[test]
fn rest_protocol_types_match_typescript_protocol_without_drift() {
    let rest_items = parse_rust_items(&read_repo_file("crates/shared-protocol/src/rest.rs"));
    let ts = parse_protocol_ts(&read_repo_file("apps/web/src/types/protocol.ts"));

    for (name, item) in &rest_items {
        match item {
            RustItemKind::Struct { fields, .. } => {
                let ts_fields = ts.interfaces.get(name).unwrap_or_else(|| {
                    panic!("protocol.ts is missing interface {name} for rest.rs struct")
                });
                assert_same_fields(
                    &format!("rest.rs {name} <-> protocol.ts"),
                    fields,
                    ts_fields,
                );
            }
            RustItemKind::Enum {
                variants,
                screaming_snake_case,
            } => {
                let alias_body = ts.aliases.get(name).unwrap_or_else(|| {
                    panic!("protocol.ts is missing enum union {name} for rest.rs enum")
                });
                let expected_values: Vec<String> = variants
                    .iter()
                    .map(|variant| {
                        if *screaming_snake_case {
                            to_screaming_snake_case(&variant.name)
                        } else {
                            variant.name.clone()
                        }
                    })
                    .collect();
                assert_eq!(
                    extract_ts_string_literals(alias_body),
                    expected_values,
                    "protocol.ts enum values drifted from rest.rs enum {name}"
                );
            }
        }
    }
}

#[test]
fn ws_and_rest_protocol_types_match_typescript_exports() {
    let rest_items = parse_rust_items(&read_repo_file("crates/shared-protocol/src/rest.rs"));
    let ws_items = parse_rust_items(&read_repo_file("crates/shared-protocol/src/ws.rs"));
    let ts = parse_protocol_ts(&read_repo_file("apps/web/src/types/protocol.ts"));

    assert!(ws_items.contains_key("ProtocolError"));
    assert!(ws_items.contains_key("WsFrame"));

    for name in WS_TS_EXPORTED_TYPES {
        let item = ws_items
            .get(name)
            .unwrap_or_else(|| panic!("ws.rs is missing TypeScript-exported type {name}"));
        match (name, item) {
            ("WsMessageType", RustItemKind::Enum { variants, .. }) => {
                let alias_body = ts
                    .aliases
                    .get(name)
                    .unwrap_or_else(|| panic!("protocol.ts is missing WsMessageType union"));
                let expected: Vec<String> =
                    variants.iter().map(|variant| variant.name.clone()).collect();
                assert_eq!(extract_ts_string_literals(alias_body), expected);
            }
            ("WsEvent", RustItemKind::Enum { variants, .. }) => {
                let alias_body = ts
                    .aliases
                    .get(name)
                    .unwrap_or_else(|| panic!("protocol.ts is missing WsEvent union"));
                let ts_variants = parse_ts_ws_event(alias_body);
                let rust_names: BTreeSet<String> =
                    variants.iter().map(|variant| variant.name.clone()).collect();
                let ts_names: BTreeSet<String> = ts_variants.keys().cloned().collect();
                assert_eq!(ts_names, rust_names, "WsEvent variant names drifted");
                for variant in variants {
                    let ts_fields = ts_variants.get(&variant.name).unwrap_or_else(|| {
                        panic!("protocol.ts WsEvent is missing variant {}", variant.name)
                    });
                    assert_same_fields(
                        &format!("ws.rs WsEvent::{} <-> protocol.ts", variant.name),
                        &variant.fields,
                        ts_fields,
                    );
                }
            }
            (_, RustItemKind::Struct { fields, .. }) => {
                let ts_fields = ts.interfaces.get(name).unwrap_or_else(|| {
                    panic!("protocol.ts is missing interface {name} for ws.rs struct")
                });
                assert_same_fields(
                    &format!("ws.rs {name} <-> protocol.ts"),
                    fields,
                    ts_fields,
                );
            }
            (_, RustItemKind::Enum { .. }) => {
                panic!("unexpected enum shape for {name}");
            }
        }
    }

    let expected_exports: BTreeSet<String> = rest_items
        .keys()
        .cloned()
        .chain(
            WS_TS_EXPORTED_TYPES
                .iter()
                .map(|name| (*name).to_string()),
        )
        .collect();
    let missing: Vec<&str> = expected_exports
        .iter()
        .map(String::as_str)
        .filter(|name| !ts.exported_names.contains(*name))
        .collect();
    let extra: Vec<&str> = ts
        .exported_names
        .iter()
        .map(String::as_str)
        .filter(|name| !expected_exports.contains(*name))
        .collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "protocol.ts export drift (missing: {missing:?}, extra: {extra:?})"
    );
}
