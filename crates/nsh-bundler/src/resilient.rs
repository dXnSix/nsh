//! Design-mode per-module fault isolation helpers for `nsh-bundler`.
//!
//! Strictly gated on `NshPlugin::design_resilient()` (`hot && allow_design_modules`)
//! and never enabled for release/production builds, `nsh run`, or `nsh test`.
//!
//! When a non-entry module fails to parse/compile or imports an unresolved
//! specifier during live design-host editing, these helpers emit a valid ESM
//! error stub that loads cleanly at module evaluation time (so barrel files
//! and sibling components keep working) and throws a prefixed `Error` only
//! when called/rendered.

use std::collections::HashSet;

/// Error prefix thrown by callable stubs generated for compile/transform errors.
pub(crate) const COMPILE_ERROR_PREFIX: &str = "[nsh-design-compile-error]";

/// Error prefix thrown by callable stubs generated for unresolved imports.
pub(crate) const MISSING_MODULE_PREFIX: &str = "[nsh-design-missing-module]";

/// Virtual module ID prefix for unresolved imports isolated in design mode.
pub(crate) const MISSING_MODULE_ID_PREFIX: &str = "\0nsh-missing:";

const MAX_CONCISE_DETAIL_CHARS: usize = 240;

/// Extracts a concise, ANSI-free, single-line diagnostic summary from a
/// compiler/bundler error string (such as oxc's rendered code frames).
pub(crate) fn concise_detail(raw: &str) -> String {
    let plain = crate::compile::strip_ansi(raw);
    let mut headline: Option<String> = None;
    let mut help: Option<String> = None;

    for line in plain.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if headline.is_none() {
            let cleaned = trimmed
                .strip_prefix("× ")
                .or_else(|| trimmed.strip_prefix('×'))
                .or_else(|| trimmed.strip_prefix("x "))
                .or_else(|| trimmed.strip_prefix("error: "))
                .unwrap_or(trimmed)
                .trim();
            if !cleaned.is_empty() {
                headline = Some(cleaned.to_owned());
            }
            continue;
        }
        if help.is_none()
            && let Some(rest) = trimmed.strip_prefix("help:")
        {
            let rest = rest.trim();
            if !rest.is_empty() {
                help = Some(rest.to_owned());
            }
        }
    }

    let mut summary = headline.unwrap_or_else(|| "compile error".to_owned());
    if let Some(help) = help {
        summary.push_str(" (help: ");
        summary.push_str(&help);
        summary.push(')');
    }
    let collapsed = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, MAX_CONCISE_DETAIL_CHARS)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Best-effort lexical scanner over (possibly broken) TypeScript/TSX source
/// extracting declared exported value identifiers so a synthetic error stub
/// can satisfy static importers and barrel re-exports.
///
/// Ignores `export default`, `export type`, `export interface`, `export declare`,
/// and `export namespace`, and deduplicates names in declaration order.
pub(crate) fn scan_exported_names(source: &str) -> Vec<String> {
    let tokens = tokenize(source);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0;

    while i < tokens.len() {
        if tokens[i] != Token::Ident("export") {
            i += 1;
            continue;
        }
        match tokens.get(i + 1) {
            Some(Token::Ident("default" | "type" | "interface" | "declare" | "namespace")) => {
                i += 2;
            }
            Some(Token::Ident("async")) => {
                if tokens.get(i + 2) == Some(&Token::Ident("function")) {
                    let name_idx = if tokens.get(i + 3) == Some(&Token::Punct('*')) {
                        i + 4
                    } else {
                        i + 3
                    };
                    if let Some(Token::Ident(name)) = tokens.get(name_idx) {
                        push_valid_ident(&mut out, &mut seen, name);
                        i = name_idx + 1;
                    } else {
                        i += 3;
                    }
                } else {
                    i += 2;
                }
            }
            Some(Token::Ident("function")) => {
                let name_idx = if tokens.get(i + 2) == Some(&Token::Punct('*')) {
                    i + 3
                } else {
                    i + 2
                };
                if let Some(Token::Ident(name)) = tokens.get(name_idx) {
                    push_valid_ident(&mut out, &mut seen, name);
                    i = name_idx + 1;
                } else {
                    i += 2;
                }
            }
            Some(Token::Ident("abstract")) => {
                if tokens.get(i + 2) == Some(&Token::Ident("class"))
                    && let Some(Token::Ident(name)) = tokens.get(i + 3)
                {
                    push_valid_ident(&mut out, &mut seen, name);
                    i += 4;
                } else {
                    i += 2;
                }
            }
            Some(Token::Ident("class" | "enum" | "let" | "var")) => {
                if let Some(Token::Ident(name)) = tokens.get(i + 2) {
                    push_valid_ident(&mut out, &mut seen, name);
                    i += 3;
                } else {
                    i += 2;
                }
            }
            Some(Token::Ident("const")) => {
                if tokens.get(i + 2) == Some(&Token::Ident("enum")) {
                    if let Some(Token::Ident(name)) = tokens.get(i + 3) {
                        push_valid_ident(&mut out, &mut seen, name);
                        i += 4;
                    } else {
                        i += 3;
                    }
                } else if let Some(Token::Ident(name)) = tokens.get(i + 2) {
                    push_valid_ident(&mut out, &mut seen, name);
                    i += 3;
                } else {
                    i += 2;
                }
            }
            Some(Token::Punct('*')) => {
                if tokens.get(i + 2) == Some(&Token::Ident("as"))
                    && let Some(Token::Ident(name)) = tokens.get(i + 3)
                {
                    push_valid_ident(&mut out, &mut seen, name);
                    i += 4;
                } else {
                    i += 2;
                }
            }
            Some(Token::Punct('{')) => {
                let mut j = i + 2;
                let mut group: Vec<&Token<'_>> = Vec::new();
                while j < tokens.len() {
                    match &tokens[j] {
                        Token::Punct(',') => {
                            extract_export_clause_item(&group, &mut out, &mut seen);
                            group.clear();
                            j += 1;
                        }
                        Token::Punct('}') => {
                            extract_export_clause_item(&group, &mut out, &mut seen);
                            j += 1;
                            break;
                        }
                        tok => {
                            group.push(tok);
                            j += 1;
                        }
                    }
                }
                i = j;
            }
            _ => {
                i += 1;
            }
        }
    }

    out
}

fn extract_export_clause_item(
    item: &[&Token<'_>],
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    if item.is_empty() {
        return;
    }
    // `type Foo` or `type Foo as Bar` is a type-only export.
    // `type` alone or `type as T` exports a value named `type`.
    if matches!(item.first(), Some(Token::Ident("type")))
        && matches!(item.get(1), Some(Token::Ident(next)) if *next != "as")
    {
        return;
    }
    if let [Token::Ident(name)] = item {
        push_valid_ident(out, seen, name);
    } else if let [
        Token::Ident(_local),
        Token::Ident("as"),
        Token::Ident(exported),
    ] = item
    {
        push_valid_ident(out, seen, exported);
    }
}

/// Scans an importer's source for named value imports (or re-exports) targeting
/// `specifier`, returning the imported binding names in order (deduplicated,
/// excluding `default` and `type`-only imports).
pub(crate) fn scan_named_imports_for(source: &str, specifier: &str) -> Vec<String> {
    let tokens = tokenize(source);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0;

    while i < tokens.len() {
        let is_import_or_export = matches!(tokens[i], Token::Ident("import" | "export"));
        if !is_import_or_export {
            i += 1;
            continue;
        }
        // `import type ...` / `export type ...`
        if tokens.get(i + 1) == Some(&Token::Ident("type"))
            && !matches!(
                tokens.get(i + 2),
                Some(Token::Punct(',') | Token::Ident("from"))
            )
        {
            i += 2;
            continue;
        }

        let mut j = i + 1;
        // Optional default binding before `{ ... }`: `import Foo, { A, B } from "..."`.
        if matches!(tokens.get(j), Some(Token::Ident(_)))
            && tokens.get(j + 1) == Some(&Token::Punct(','))
        {
            j += 2;
        }

        if tokens.get(j) != Some(&Token::Punct('{')) {
            i += 1;
            continue;
        }

        // Collect `{ ... }` clause.
        j += 1;
        let mut names_in_clause: Vec<&str> = Vec::new();
        let mut group: Vec<&Token<'_>> = Vec::new();
        let mut closed = false;
        while j < tokens.len() {
            match &tokens[j] {
                Token::Punct(',') => {
                    if let Some(name) = extract_import_clause_item(&group) {
                        names_in_clause.push(name);
                    }
                    group.clear();
                    j += 1;
                }
                Token::Punct('}') => {
                    if let Some(name) = extract_import_clause_item(&group) {
                        names_in_clause.push(name);
                    }
                    j += 1;
                    closed = true;
                    break;
                }
                tok => {
                    group.push(tok);
                    j += 1;
                }
            }
        }

        if closed
            && tokens.get(j) == Some(&Token::Ident("from"))
            && let Some(Token::Str(spec)) = tokens.get(j + 1)
            && *spec == specifier
        {
            for name in names_in_clause {
                push_valid_ident(&mut out, &mut seen, name);
            }
            i = j + 2;
            continue;
        }

        i = j;
    }

    out
}

fn extract_import_clause_item<'a>(item: &[&Token<'a>]) -> Option<&'a str> {
    if item.is_empty() {
        return None;
    }
    // `type Foo` or `type Foo as Bar` is a type-only import.
    if matches!(item.first(), Some(Token::Ident("type")))
        && matches!(item.get(1), Some(Token::Ident(next)) if *next != "as")
    {
        return None;
    }
    match item {
        [Token::Ident(imported)] => Some(*imported),
        [
            Token::Ident(imported),
            Token::Ident("as"),
            Token::Ident(_local),
        ] => Some(*imported),
        _ => None,
    }
}

/// Generates a valid ESM JS error stub for a module that failed to compile.
///
/// The stub does not throw at module evaluation time (so barrel files and
/// sibling modules continue loading) and throws
/// `Error("[nsh-design-compile-error] <rel>: <detail>")` when called.
pub(crate) fn build_compile_error_stub(
    rel: &str,
    detail: &str,
    exported_names: &[String],
) -> String {
    let message = format!("{COMPILE_ERROR_PREFIX} {rel}: {detail}");
    build_error_stub("__nshDesignCompileError", &message, exported_names)
}

/// Generates a valid ESM JS error stub for an unresolved import specifier.
///
/// The stub does not throw at module evaluation time and throws
/// `Error("[nsh-design-missing-module] <spec> (imported by <importer_rel>)")`
/// when called.
pub(crate) fn build_missing_module_stub(
    spec: &str,
    importer_rel: &str,
    names: &[String],
) -> String {
    let message = format!("{MISSING_MODULE_PREFIX} {spec} (imported by {importer_rel})");
    build_error_stub("__nshDesignMissingModule", &message, names)
}

fn build_error_stub(fn_name: &str, message: &str, names: &[String]) -> String {
    let msg_json = serde_json::to_string(message).expect("error message serializes as JSON");
    let mut code = format!(
        "function {fn_name}() {{\n  throw new Error({msg_json});\n}}\nexport default {fn_name};\n"
    );
    let mut seen = HashSet::new();
    for name in names {
        if !is_valid_js_export_ident(name) || !seen.insert(name.as_str()) {
            continue;
        }
        if name == fn_name {
            code.push_str(&format!("export {{ {fn_name} }};\n"));
        } else {
            code.push_str(&format!("export const {name} = {fn_name};\n"));
        }
    }
    code
}

/// Encodes a deterministic virtual module ID for an unresolved import:
/// `\0nsh-missing:<encoded_spec>|<encoded_importer>|<comma_names>`.
pub(crate) fn encode_missing_module_id(spec: &str, importer_rel: &str, names: &[String]) -> String {
    let enc_spec = percent_encode(spec);
    let enc_importer = percent_encode(importer_rel);
    let filtered: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| is_valid_js_export_ident(n))
        .collect();
    format!(
        "{MISSING_MODULE_ID_PREFIX}{enc_spec}|{enc_importer}|{}",
        filtered.join(",")
    )
}

/// Decodes a virtual module ID produced by [`encode_missing_module_id`].
pub(crate) fn decode_missing_module_id(id: &str) -> Option<(String, String, Vec<String>)> {
    let rest = id.strip_prefix(MISSING_MODULE_ID_PREFIX)?;
    let (enc_spec, rest) = rest.split_once('|')?;
    let (enc_importer, comma_names) = rest.split_once('|')?;
    let spec = percent_decode(enc_spec)?;
    let importer_rel = percent_decode(enc_importer)?;
    let names = if comma_names.is_empty() {
        Vec::new()
    } else {
        comma_names
            .split(',')
            .filter(|n| is_valid_js_export_ident(n))
            .map(str::to_owned)
            .collect()
    };
    Some((spec, importer_rel, names))
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_val(*bytes.get(i + 1)?)?;
            let lo = hex_val(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn push_valid_ident(out: &mut Vec<String>, seen: &mut HashSet<String>, name: &str) {
    if is_valid_js_export_ident(name) && seen.insert(name.to_owned()) {
        out.push(name.to_owned());
    }
}

fn is_valid_js_export_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
        return false;
    }
    !matches!(
        name,
        "default"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "implements"
            | "import"
            | "in"
            | "instanceof"
            | "interface"
            | "let"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "static"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
            | "await"
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Token<'a> {
    Ident(&'a str),
    Str(&'a str),
    Punct(char),
}

fn tokenize(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment.
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment.
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Single- or double-quoted string literal (stops at newline so an
        // unclosed quote in broken JSX cannot swallow the rest of the file).
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i + 1;
            i = start;
            let mut closed = false;
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    closed = true;
                    break;
                }
                i += 1;
            }
            if closed {
                tokens.push(Token::Str(&source[start..i]));
                i += 1;
            } else {
                // Unclosed quote: do not swallow past the newline.
                tokens.push(Token::Punct(quote as char));
            }
            continue;
        }
        // Template literal: only skip if a closing backtick exists so an
        // unclosed template literal in broken code cannot hide later exports.
        if b == b'`' {
            let mut j = i + 1;
            let mut closed = false;
            while j < len {
                if bytes[j] == b'\\' && j + 1 < len {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'`' {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if closed {
                i = j + 1;
            } else {
                tokens.push(Token::Punct('`'));
                i += 1;
            }
            continue;
        }
        // Identifier.
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            tokens.push(Token::Ident(&source[start..i]));
            continue;
        }
        // ASCII punctuation or digits.
        if b.is_ascii() {
            tokens.push(Token::Punct(b as char));
            i += 1;
        } else {
            // Advance safely over multi-byte UTF-8 character.
            let ch = source[i..].chars().next().expect("non-empty UTF-8 slice");
            i += ch.len_utf8();
        }
    }

    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resilient_scan_exported_names_extracts_values_from_broken_tsx() {
        let src = r#"
// export const CommentedOut = 1;
/* export function AlsoCommented() {} */
export type CardProps = { title: string };
export interface CardState { open: boolean }
export default function DefaultCard() { return <View />; }
export function NamedFn() { return <Text>unclosed
export async function AsyncFn() {}
export const ConstVal = 42;
export let LetVal = "export const InString = 1";
export var VarVal = 1;
export class Widget {}
export abstract class BaseWidget {}
export enum Mode { A, B }
export const enum FastMode { X }
export * as Helpers from "./helpers";
export { Alpha, Beta as Gamma, type IgnoredType, default as ReDefault };
export function NamedFn() {} // duplicate
"#;
        assert_eq!(
            scan_exported_names(src),
            vec![
                "NamedFn",
                "AsyncFn",
                "ConstVal",
                "LetVal",
                "VarVal",
                "Widget",
                "BaseWidget",
                "Mode",
                "FastMode",
                "Helpers",
                "Alpha",
                "Gamma",
                "ReDefault",
            ]
        );
    }

    #[test]
    fn resilient_scan_named_imports_for_handles_imports_reexports_and_types() {
        let src = r#"
import type { OnlyType } from "./Badge";
import DefaultBadge, { Badge, Pill as P, type BadgeProps } from "./Badge";
import { Extra } from './Badge';
import { Unrelated } from "./Other";
export { ReBadge, OldName as NewName, type ReType } from "./Badge";
export function Broken() { return <View><Badge
"#;
        assert_eq!(
            scan_named_imports_for(src, "./Badge"),
            vec!["Badge", "Pill", "Extra", "ReBadge", "OldName"]
        );
        assert_eq!(scan_named_imports_for(src, "./Other"), vec!["Unrelated"]);
        assert!(scan_named_imports_for(src, "./Missing").is_empty());
    }

    #[test]
    fn resilient_virtual_missing_id_roundtrips_cleanly() {
        let id = encode_missing_module_id(
            "./FutureBadge",
            "src/components/Card.meta.tsx",
            &["FutureBadge".into(), "Pill".into()],
        );
        assert!(id.starts_with(MISSING_MODULE_ID_PREFIX));
        assert!(!id.contains('/'));
        let decoded = decode_missing_module_id(&id).expect("decodes");
        assert_eq!(
            decoded,
            (
                "./FutureBadge".to_owned(),
                "src/components/Card.meta.tsx".to_owned(),
                vec!["FutureBadge".to_owned(), "Pill".to_owned()],
            )
        );
    }

    #[test]
    fn resilient_stubs_generate_valid_esm_with_expected_prefixes() {
        let compile_stub = build_compile_error_stub(
            "src/Card.meta.tsx",
            "Unexpected token `<`",
            &["Card".into(), "default".into()],
        );
        assert!(compile_stub.contains("function __nshDesignCompileError()"));
        assert!(
            compile_stub.contains("[nsh-design-compile-error] src/Card.meta.tsx: Unexpected token")
        );
        assert!(compile_stub.contains("export default __nshDesignCompileError;"));
        assert!(compile_stub.contains("export const Card = __nshDesignCompileError;"));
        assert!(!compile_stub.contains("export const default"));

        let missing_stub = build_missing_module_stub(
            "./FutureBadge",
            "src/Card.meta.tsx",
            &["FutureBadge".into()],
        );
        assert!(missing_stub.contains("function __nshDesignMissingModule()"));
        assert!(
            missing_stub.contains(
                "[nsh-design-missing-module] ./FutureBadge (imported by src/Card.meta.tsx)"
            )
        );
        assert!(missing_stub.contains("export default __nshDesignMissingModule;"));
        assert!(missing_stub.contains("export const FutureBadge = __nshDesignMissingModule;"));
    }

    #[test]
    fn resilient_concise_detail_strips_ansi_and_extracts_headline_and_help() {
        let raw = "\u{1b}[31m  × `tinto/primitives` has no export `Stack`\u{1b}[0m\n\
                     ╭─[1:10]\n\
                   1 │ import { Stack } from \"tinto/primitives\";\n\
                     ╰────\n\
                     help: did you mean `Box`?\n";
        assert_eq!(
            concise_detail(raw),
            "`tinto/primitives` has no export `Stack` (help: did you mean `Box`?)"
        );
    }
}
