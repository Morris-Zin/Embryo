// Khitmee Desktop native Frappe rendering engine.
#![allow(unused_imports, dead_code)]
use crate::*;
#[cfg(feature = "encrypted-catalog")]
use khitmee_catalog::{hex_key, load_or_create_key, EncryptedStore};
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::views::retry_when_busy;
use khitmee_erp::{ErpClient, SaleItem};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrappeListJsConfig {
    pub(crate) add_fields: Vec<String>,
    pub(crate) filters: Vec<(String, String, String)>,
    pub(crate) formatters: std::collections::HashMap<String, String>,
    pub(crate) renames: std::collections::HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FrappeFormScriptCall {
    ToggleDisplay(String),
    GridDocfieldProperty { table: String, arguments: String },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FrappeJsToken {
    Identifier(String),
    String(String),
    Number(f64),
    Operator(&'static str),
    End,
}

pub(crate) fn frappe_js_lex(expression: &str) -> Vec<FrappeJsToken> {
    let chars = expression.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let character = chars[index];
        if character.is_whitespace() {
            index += 1;
            continue;
        }
        if character == '\'' || character == '"' {
            let quote = character;
            index += 1;
            let mut value = String::new();
            while index < chars.len() {
                if chars[index] == '\\' && index + 1 < chars.len() {
                    value.push(chars[index + 1]);
                    index += 2;
                    continue;
                }
                if chars[index] == quote {
                    index += 1;
                    break;
                }
                value.push(chars[index]);
                index += 1;
            }
            tokens.push(FrappeJsToken::String(value));
            continue;
        }
        if character.is_ascii_digit() || (character == '-' && chars.get(index + 1).is_some_and(|next| next.is_ascii_digit())) {
            let start = index;
            index += 1;
            while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == '.') {
                index += 1;
            }
            let number = chars[start..index].iter().collect::<String>().parse::<f64>().unwrap_or(0.0);
            tokens.push(FrappeJsToken::Number(number));
            continue;
        }
        if character.is_ascii_alphabetic() || matches!(character, '_' | '$') {
            let start = index;
            index += 1;
            while index < chars.len() && (chars[index].is_ascii_alphanumeric() || matches!(chars[index], '_' | '$' | '.')) {
                index += 1;
            }
            tokens.push(FrappeJsToken::Identifier(chars[start..index].iter().collect()));
            continue;
        }
        let rest = chars[index..].iter().collect::<String>();
        let operator = ["===", "!==", "==", "!=", ">=", "<=", "&&", "||", "!", ">", "<", "(", ")", ",", "?", ":", "+"]
            .iter()
            .find(|operator| rest.starts_with(**operator));
        if let Some(operator) = operator {
            tokens.push(FrappeJsToken::Operator(operator));
            index += operator.len();
        } else {
            index += 1;
        }
    }
    tokens.push(FrappeJsToken::End);
    tokens
}

pub(crate) fn frappe_js_truthy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(flag) => *flag,
        serde_json::Value::Number(number) => number.as_f64().unwrap_or(0.0) != 0.0,
        serde_json::Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

pub(crate) fn frappe_js_number(value: &serde_json::Value) -> f64 {
    match value {
        serde_json::Value::Number(number) => number.as_f64().unwrap_or(0.0),
        serde_json::Value::Bool(flag) => i32::from(*flag) as f64,
        serde_json::Value::String(text) => text.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

pub(crate) fn frappe_js_equal(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    match (left, right) {
        (serde_json::Value::String(a), serde_json::Value::String(b)) => a == b,
        (serde_json::Value::Bool(a), serde_json::Value::Bool(b)) => a == b,
        (serde_json::Value::Null, serde_json::Value::Null) => true,
        _ if matches!(left, serde_json::Value::Number(_) | serde_json::Value::Bool(_)) || matches!(right, serde_json::Value::Number(_) | serde_json::Value::Bool(_)) => {
            frappe_js_number(left) == frappe_js_number(right)
        }
        _ => left == right,
    }
}

pub(crate) struct FrappeJsEvaluator<'a> {
    tokens: Vec<FrappeJsToken>,
    position: usize,
    doc: &'a serde_json::Value,
    locals: &'a std::collections::HashMap<String, serde_json::Value>,
}

impl<'a> FrappeJsEvaluator<'a> {
    fn peek(&self) -> &FrappeJsToken {
        self.tokens.get(self.position).unwrap_or(&FrappeJsToken::End)
    }

    fn take(&mut self) -> FrappeJsToken {
        let token = self.peek().clone();
        self.position += 1;
        token
    }

    fn accept_operator(&mut self, operator: &'static str) -> bool {
        if self.peek() == &FrappeJsToken::Operator(operator) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn evaluate(&mut self) -> Option<serde_json::Value> {
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Option<serde_json::Value> {
        let condition = self.parse_or()?;
        if self.accept_operator("?") {
            let yes = self.parse_ternary()?;
            if !self.accept_operator(":") {
                return None;
            }
            let no = self.parse_ternary()?;
            return Some(if frappe_js_truthy(&condition) { yes } else { no });
        }
        Some(condition)
    }

    fn parse_or(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_and()?;
        while self.accept_operator("||") {
            let right = self.parse_and()?;
            // JavaScript `||` yields the first truthy operand's value, not a boolean —
            // pervasive in depends_on fallbacks like `doc.a || doc.__onload.a` whose
            // result feeds membership tests such as `['x'].includes(...)`.
            left = if frappe_js_truthy(&left) { left } else { right };
        }
        Some(left)
    }

    fn parse_and(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_equality()?;
        while self.accept_operator("&&") {
            let right = self.parse_equality()?;
            left = if frappe_js_truthy(&left) { right } else { left };
        }
        Some(left)
    }

    fn parse_equality(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_additive()?;
        loop {
            let operator = if self.accept_operator("===") || self.accept_operator("==") {
                Some("==")
            } else if self.accept_operator("!==") || self.accept_operator("!=") {
                Some("!=")
            } else {
                None
            };
            let Some(operator) = operator else { break };
            let right = self.parse_additive()?;
            let equal = frappe_js_equal(&left, &right);
            left = serde_json::Value::Bool(if operator == "==" { equal } else { !equal });
        }
        Some(left)
    }

    fn parse_additive(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_relational()?;
        while self.accept_operator("+") {
            let right = self.parse_relational()?;
            left = match (left, right) {
                (serde_json::Value::String(a), serde_json::Value::String(b)) => serde_json::Value::String(a + &b),
                (serde_json::Value::String(a), b) => serde_json::Value::String(a + &frappe_compare_text(Some(&b))),
                (a, serde_json::Value::String(b)) => serde_json::Value::String(frappe_compare_text(Some(&a)) + &b),
                (a, b) => serde_json::json!(frappe_js_number(&a) + frappe_js_number(&b)),
            };
        }
        Some(left)
    }

    fn parse_relational(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_unary()?;
        loop {
            let operator = if self.accept_operator(">=") {
                Some(">=")
            } else if self.accept_operator("<=") {
                Some("<=")
            } else if self.accept_operator(">") {
                Some(">")
            } else if self.accept_operator("<") {
                Some("<")
            } else {
                None
            };
            let Some(operator) = operator else { break };
            let right = self.parse_unary()?;
            let a = frappe_js_number(&left);
            let b = frappe_js_number(&right);
            left = serde_json::Value::Bool(match operator {
                ">" => a > b,
                "<" => a < b,
                ">=" => a >= b,
                "<=" => a <= b,
                _ => false,
            });
        }
        Some(left)
    }

    fn parse_unary(&mut self) -> Option<serde_json::Value> {
        if self.accept_operator("!") {
            return self.parse_unary().map(|value| serde_json::Value::Bool(!frappe_js_truthy(&value)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<serde_json::Value> {
        match self.take() {
            FrappeJsToken::String(text) => Some(serde_json::Value::String(text)),
            FrappeJsToken::Number(number) => Some(serde_json::json!(number)),
            FrappeJsToken::Operator("(") => {
                let value = self.parse_ternary();
                if !self.accept_operator(")") {
                    return None;
                }
                value
            }
            FrappeJsToken::Identifier(identifier) => {
                if self.peek() == &FrappeJsToken::Operator("(") {
                    self.take();
                    let mut first = serde_json::Value::Null;
                    if !self.accept_operator(")") {
                        first = self.parse_ternary().unwrap_or(serde_json::Value::Null);
                        while self.accept_operator(",") {
                            let _ = self.parse_ternary();
                        }
                        if !self.accept_operator(")") {
                            return None;
                        }
                    }
                    return match identifier.as_str() {
                        "cint" | "flt" => Some(serde_json::json!(frappe_js_number(&first))),
                        "__" | "frappe.utils.escape_html" | "String" => Some(first),
                        "frm.is_new" => Some(serde_json::Value::Bool(frappe_truthy(self.doc.get("__islocal")))),
                        _ => None,
                    };
                }
                match identifier.as_str() {
                    "true" => Some(serde_json::Value::Bool(true)),
                    "false" => Some(serde_json::Value::Bool(false)),
                    "null" | "undefined" => Some(serde_json::Value::Null),
                    "value" => self.locals.get("value").cloned(),
                    _ => {
                        if let Some(local) = self.locals.get(&identifier) {
                            return Some(local.clone());
                        }
                        if identifier == "parent" {
                            if let Some(parent) = self.locals.get("parent") {
                                return Some(parent.clone());
                            }
                        }
                        if let Some(path) = identifier.strip_prefix("parent.") {
                            if let Some(parent) = self.locals.get("parent") {
                                let mut current = parent;
                                let mut resolved = true;
                                for part in path.split('.') {
                                    if let Some(next) = current.get(part) {
                                        current = next;
                                    } else {
                                        resolved = false;
                                        break;
                                    }
                                }
                                return Some(if resolved { current.clone() } else { serde_json::Value::Null });
                            }
                        }
                        let path = identifier
                            .strip_prefix("frm.doc.")
                            .or_else(|| identifier.strip_prefix("doc."))
                            .unwrap_or(&identifier);
                        // JavaScript resolves missing document members to undefined,
                        // which is falsy; aborting evaluation would invert negated
                        // existence checks such as `!frm.doc.parent_field`.
                        let mut current = self.doc;
                        let mut resolved = true;
                        for part in path.split('.') {
                            if let Some(next) = current.get(part) {
                                current = next;
                            } else {
                                resolved = false;
                                break;
                            }
                        }
                        if resolved { Some(current.clone()) } else { Some(serde_json::Value::Null) }
                    }
                }
            }
            _ => None,
        }
    }
}



pub(crate) fn frappe_normalize_js_idioms(expression: &str, doc: &serde_json::Value, locals: &std::collections::HashMap<String, serde_json::Value>) -> String {
    // Pervasive Frappe depends_on idioms normalized before parsing:
    // - optional chaining `?.` degrades to plain member access (resolution is already null-safe)
    // - `frappe.session.user` binds the runtime session user
    // - `['a', 'b'].includes(expr)` evaluates recursively to a boolean literal
    let mut normalized = expression.replace("?.", ".");
    let session_user = FRAPPE_SESSION_USER.get().cloned().unwrap_or_else(|| "Administrator".to_owned());
    if normalized.contains("frappe.session.user") {
        normalized = normalized.replace("frappe.session.user", &format!("\"{session_user}\""));
    }
    static INCLUDES_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"\[([^\]]*)\]\s*\.\s*includes\(([^()]+)\)"#).unwrap()
    });
    static QUOTED_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r#"["']([^"']*)["']"#).unwrap());
    if normalized.contains("includes") {
        let includes_re = &*INCLUDES_RE;
        loop {
            let Some(found) = includes_re.find(&normalized) else { break };
            let range = found.range();
            let (array_src, inner_src) = (found.as_str().to_owned(), normalized[range.clone()].to_owned());
            let captures = includes_re.captures(&array_src).unwrap();
            let inner = captures.get(2).map(|value| value.as_str()).unwrap_or_default();
            let inner_value = frappe_eval_js_subset(inner, doc, locals);
            let matched = if let Some(value) = inner_value {
                let needle = frappe_compare_text(Some(&value));
                let array_body = captures.get(1).map(|v| v.as_str()).unwrap_or_default().to_owned();
                let mut found_match = false;
                for capture in QUOTED_RE.captures_iter(&array_body) {
                    if capture.get(1).map(|v| v.as_str()).unwrap_or_default() == needle {
                        found_match = true;
                        break;
                    }
                }
                found_match
            } else {
                false
            };
            let _ = inner_src;
            normalized = format!("{}{}{}", &normalized[..range.start], if matched { "true" } else { "false" }, &normalized[range.end..]);
        }
    }
    normalized
}

pub(crate) fn frappe_eval_js_subset(expression: &str, doc: &serde_json::Value, locals: &std::collections::HashMap<String, serde_json::Value>) -> Option<serde_json::Value> {
    let normalized = frappe_normalize_js_idioms(expression, doc, locals);
    let mut evaluator = FrappeJsEvaluator {
        tokens: frappe_js_lex(&normalized),
        position: 0,
        doc,
        locals,
    };
    evaluator.evaluate()
}

pub(crate) fn frappe_js_balanced_block(text: &str, start: usize, open: char, close: char) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(start).copied() != Some(open as u8) {
        return None;
    }
    let mut depth = 0usize;
    let mut index = start;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active_quote) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active_quote {
                quote = None;
            }
        } else if matches!(byte, b'\'' | b'"') {
            quote = Some(byte);
        } else if byte == open as u8 {
            depth += 1;
        } else if byte == close as u8 {
            depth -= 1;
            if depth == 0 {
                return Some((text[start + 1..index].to_owned(), index + 1));
            }
        }
        index += 1;
    }
    None
}


pub(crate) fn frappe_js_function_bodies(js: &str) -> std::collections::HashMap<String, Vec<String>> {
    let mut functions: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    if let Ok(function_re) = regex::Regex::new(r#"([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::\s*(?:async\s+)?function\s*)?\([^(){}\n]*\)\s*\{"#) {
        for capture in function_re.captures_iter(js) {
            let Some(matched) = capture.get(0) else { continue };
            if matches!(&capture[1], "if" | "else" | "for" | "while" | "switch" | "catch" | "function") {
                continue;
            }
            if let Some((body, _)) = frappe_js_balanced_block(js, matched.end().saturating_sub(1), '{', '}') {
                functions.entry(capture[1].to_owned()).or_default().push(body);
            }
        }
    }
    functions
}

pub(crate) fn frappe_js_skip_space(text: &str, mut position: usize) -> usize {
    while text.as_bytes().get(position).is_some_and(|byte| byte.is_ascii_whitespace()) {
        position += 1;
    }
    position
}

pub(crate) fn frappe_js_starts_keyword(text: &str, position: usize, keyword: &str) -> bool {
    text.get(position..).is_some_and(|rest| rest.starts_with(keyword))
        && text.as_bytes().get(position + keyword.len()).is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_' && *byte != b'$')
        && position.checked_sub(1).and_then(|before| text.as_bytes().get(before)).is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_' && *byte != b'$')
}


pub(crate) fn frappe_js_translation_literal(expression: &str) -> Option<String> {
    let trimmed = expression.trim();
    if !trimmed.starts_with("__") {
        return None;
    }
    let open = trimmed.find('(')?;
    let (arguments, _) = frappe_js_balanced_block(trimmed, open, '(', ')')?;
    let first = frappe_js_split_top_level_commas(&arguments).into_iter().next()?;
    let first = first.trim();
    let quote = first.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    first[1..].find(quote).map(|end| first[1..end + 1].to_owned())
}

pub(crate) fn frappe_js_short_circuited(region: &str, position: usize, doc: &serde_json::Value) -> bool {
    // oracle-consistent `expr && frm.method()` gating: the call only executes when the
    // left operand is truthy, so scan backwards for an && chain and evaluate its operand.
    let bytes = region.as_bytes();
    let mut index = position;
    while index > 0 && bytes[index - 1].is_ascii_whitespace() {
        index -= 1;
    }
    if index < 2 || &region[index - 2..index] != "&&" {
        return false;
    }
    index -= 2;
    while index > 0 && bytes[index - 1].is_ascii_whitespace() {
        index -= 1;
    }
    let end = index;
    while index > 0 {
        let character = bytes[index - 1];
        if character.is_ascii_alphanumeric() || matches!(character, b'_' | b'.' | b'$' | b'\'' | b'"' | b'!') {
            index -= 1;
        } else {
            break;
        }
    }
    if index == end {
        return false;
    }
    let expression = &region[index..end];
    match frappe_eval_js_subset(expression, doc, &std::collections::HashMap::new()) {
        Some(value) => !frappe_js_truthy(&value),
        None => false,
    }
}

pub(crate) fn frappe_scan_custom_actions(
    region: &str,
    functions: &std::collections::HashMap<String, Vec<String>>,
    doc: &serde_json::Value,
    depth: usize,
    output: &mut Vec<String>,
    intros: &mut Vec<String>,
) {
    frappe_scan_form_script(region, functions, doc, depth, output, intros, None);
}

fn frappe_js_quoted_literal(text: &str, start: usize) -> Option<(String, usize)> {
    let quote = *text.as_bytes().get(start)?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let mut end = start + 1;
    let mut escaped = false;
    while end < text.len() {
        let byte = text.as_bytes()[end];
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == quote {
            return Some((text[start + 1..end].to_owned(), end + 1));
        }
        end += 1;
    }
    None
}

fn frappe_grid_docfield_update_call(text: &str, position: usize) -> Option<(String, String, usize)> {
    let mut cursor = position;
    for prefix in ["this.frm.", "me.frm.", "frm."] {
        if text[cursor..].starts_with(prefix) {
            cursor += prefix.len();
            break;
        }
    }
    if cursor == position {
        return None;
    }

    let mut table = None;
    if text[cursor..].starts_with("fields_dict[") {
        cursor += "fields_dict[".len();
        cursor = frappe_js_skip_space(text, cursor);
        let (literal, end) = frappe_js_quoted_literal(text, cursor)?;
        cursor = frappe_js_skip_space(text, end);
        if text.as_bytes().get(cursor).copied() != Some(b']') {
            return None;
        }
        cursor += 1;
        table = Some(literal);
    } else if text[cursor..].starts_with("fields_dict.") {
        cursor += "fields_dict.".len();
        let start = cursor;
        while text.as_bytes().get(cursor).is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'$')) {
            cursor += 1;
        }
        if cursor == start {
            return None;
        }
        table = Some(text[start..cursor].to_owned());
    } else if text[cursor..].starts_with("get_field(") {
        cursor += "get_field(".len();
        cursor = frappe_js_skip_space(text, cursor);
        let (literal, end) = frappe_js_quoted_literal(text, cursor)?;
        cursor = frappe_js_skip_space(text, end);
        if text.as_bytes().get(cursor).copied() != Some(b')') {
            return None;
        }
        cursor += 1;
        table = Some(literal);
    }
    let table = table?;

    const METHOD: &str = ".grid.update_docfield_property";
    if !text[cursor..].starts_with(METHOD) {
        return None;
    }
    cursor += METHOD.len();
    cursor = frappe_js_skip_space(text, cursor);
    let (arguments, end) = frappe_js_balanced_block(text, cursor, '(', ')')?;
    Some((table, arguments, end))
}

fn frappe_scan_form_script(
    region: &str,
    functions: &std::collections::HashMap<String, Vec<String>>,
    doc: &serde_json::Value,
    depth: usize,
    output: &mut Vec<String>,
    intros: &mut Vec<String>,
    mut visibility: Option<&mut Vec<FrappeFormScriptCall>>,
) -> bool {
    if depth > 4 {
        return false;
    }
    let bytes = region.as_bytes();
    let mut position = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while position < bytes.len() {
        if !region.is_char_boundary(position) {
            position += 1;
            continue;
        }
        let byte = bytes[position];
        if let Some(active_quote) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active_quote {
                quote = None;
            }
            position += 1;
            continue;
        }
        if region[position..].starts_with("//") {
            position = region[position..].find('\n').map_or(bytes.len(), |offset| position + offset + 1);
            continue;
        }
        if let Some(comment) = region[position..].strip_prefix("/*") {
            position = comment.find("*/").map_or(bytes.len(), |offset| position + offset + 4);
            continue;
        }
        if matches!(byte, b'\'' | b'"' | b'`') {
            quote = Some(byte);
            position += 1;
            continue;
        }
        if frappe_js_starts_keyword(region, position, "if") {
            let mut cursor = frappe_js_skip_space(region, position + 2);
            let mut branch_taken = false;
            let mut chain_end = cursor;
            loop {
                if bytes.get(cursor).copied() != Some(b'(') {
                    break;
                }
                let Some((condition, condition_end)) = frappe_js_balanced_block(region, cursor, '(', ')') else { break };
                cursor = frappe_js_skip_space(region, condition_end);
                if bytes.get(cursor).copied() != Some(b'{') {
                    break;
                }
                let Some((body, body_end)) = frappe_js_balanced_block(region, cursor, '{', '}') else { break };
                chain_end = body_end;
                let truthy = frappe_eval_js_subset(&condition, doc, &std::collections::HashMap::new())
                    .map(|value| frappe_js_truthy(&value))
                    .unwrap_or(false);
                if truthy && !branch_taken {
                    if frappe_scan_form_script(&body, functions, doc, depth + 1, output, intros, visibility.as_deref_mut()) {
                        return true;
                    }
                    branch_taken = true;
                }
                let mut after = frappe_js_skip_space(region, chain_end);
                if !frappe_js_starts_keyword(region, after, "else") {
                    chain_end = after;
                    break;
                }
                after = frappe_js_skip_space(region, after + 4);
                if bytes.get(after).copied() == Some(b'{') {
                    if let Some((else_body, else_end)) = frappe_js_balanced_block(region, after, '{', '}') {
                        if !branch_taken {
                            if frappe_scan_form_script(&else_body, functions, doc, depth + 1, output, intros, visibility.as_deref_mut()) {
                                return true;
                            }
                        }
                        chain_end = else_end;
                    }
                    break;
                }
                if !frappe_js_starts_keyword(region, after, "if") {
                    chain_end = after;
                    break;
                }
                cursor = frappe_js_skip_space(region, after + 2);
            }
            position = chain_end.max(position + 2);
            continue;
        }
        if region[position..].starts_with("frm.") && frappe_js_short_circuited(region, position, doc) {
            position += 4;
            continue;
        }
        if let Some(calls) = visibility.as_deref_mut() {
            if frappe_js_starts_keyword(region, position, "return") {
                return true;
            }
            if region[position..].starts_with("frm.toggle_display(") {
                let open = position + "frm.toggle_display".len();
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    calls.push(FrappeFormScriptCall::ToggleDisplay(arguments));
                    position = end;
                    continue;
                }
            }
            if let Some((table, arguments, end)) = frappe_grid_docfield_update_call(region, position) {
                calls.push(FrappeFormScriptCall::GridDocfieldProperty { table, arguments });
                position = end;
                continue;
            }
        }
        if region[position..].starts_with("frm.trigger") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    let name = arguments
                        .trim()
                        .trim_matches(|character| character == '\'' || character == '"');
                    if let Some(bodies) = functions.get(name) {
                        for body in bodies {
                            frappe_scan_form_script(body, functions, doc, depth + 1, output, intros, visibility.as_deref_mut());
                        }
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.events.") {
            let start = position + "frm.events.".len();
            let end = region[start..]
                .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_' || character == '$'))
                .map(|offset| start + offset)
                .unwrap_or(start);
            if end > start {
                if let Some(bodies) = functions.get(&region[start..end]) {
                    for body in bodies {
                        frappe_scan_form_script(body, functions, doc, depth + 1, output, intros, visibility.as_deref_mut());
                    }
                }
            }
        } else if region[position..].starts_with("frm.disable_save") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((_, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    if !output.iter().any(|item| item == "__disable_save__") {
                        output.push("__disable_save__".to_owned());
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.set_read_only") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    if arguments.trim().is_empty() && !output.iter().any(|item| item == "__set_read_only__") {
                        output.push("__set_read_only__".to_owned());
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.set_intro") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    if let Some(text) = frappe_js_translation_literal(arguments.trim()) {
                        if !intros.contains(&text) {
                            intros.push(text);
                        }
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.add_custom_button") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    let parts = frappe_js_split_top_level_commas(&arguments);
                    let label = parts.first().and_then(|part| frappe_js_translation_literal(part));
                    let group = parts.get(2).and_then(|part| frappe_js_translation_literal(part));
                    if let Some(mut label) = group.or(label) {
                        if parts.get(2).and_then(|part| frappe_js_translation_literal(part)).is_some() {
                            label.push_str("  ⌄");
                        }
                        if !output.contains(&label) {
                            output.push(label);
                        }
                    }
                    position = end;
                    continue;
                }
            }
        }
        position += 1;
    }
    false
}

pub(crate) fn frappe_form_script_calls(js: &str, document: &serde_json::Value) -> Vec<FrappeFormScriptCall> {
    let functions = frappe_js_function_bodies(js);
    let mut calls = Vec::new();
    for handler in ["setup", "onload", "refresh", "onload_post_render"] {
        if let Some(bodies) = functions.get(handler) {
            for body in bodies {
                frappe_scan_form_script(body, &functions, document, 0, &mut Vec::new(), &mut Vec::new(), Some(&mut calls));
            }
        }
    }
    calls
}

pub(crate) fn frappe_custom_action_labels(meta: &serde_json::Value, document: &serde_json::Value) -> Vec<String> {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return Vec::new();
    }
    let functions = frappe_js_function_bodies(js);
    let mut labels = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        for body in refresh {
            frappe_scan_custom_actions(body, &functions, document, 0, &mut labels, &mut Vec::new());
        }
    }
    labels.retain(|label| !label.starts_with("__"));
    labels
}

pub(crate) fn frappe_form_js_global_read_only(meta: &serde_json::Value, document: &serde_json::Value) -> bool {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return false;
    }
    let functions = frappe_js_function_bodies(js);
    let mut markers = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        for body in refresh {
            frappe_scan_custom_actions(body, &functions, document, 0, &mut markers, &mut Vec::new());
        }
    }
    markers.iter().any(|marker| marker == "__set_read_only__")
}

pub(crate) fn frappe_form_js_save_disabled(meta: &serde_json::Value, document: &serde_json::Value) -> bool {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return false;
    }
    let functions = frappe_js_function_bodies(js);
    let mut markers = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        for body in refresh {
            frappe_scan_custom_actions(body, &functions, document, 0, &mut markers, &mut Vec::new());
        }
    }
    markers.iter().any(|marker| marker == "__disable_save__")
}

pub(crate) fn frappe_form_intro_text(meta: &serde_json::Value, document: &serde_json::Value) -> Option<String> {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return None;
    }
    let functions = frappe_js_function_bodies(js);
    let mut intros = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        for body in refresh {
            frappe_scan_custom_actions(body, &functions, document, 0, &mut Vec::new(), &mut intros);
        }
    }
    intros.into_iter().next()
}

pub(crate) fn frappe_custom_action_width(label: &str) -> f32 {
    label.chars().map(|character| match character {
        ' ' => 4.0,
        '/' => 5.0,
        'i' | 'j' | 'l' | 'I' => 3.0,
        't' | 'r' | 'f' => 5.0,
        's' => 7.0,
        'a' | 'c' | 'd' | 'h' | 'k' | 'n' | 'u' | 'v' | 'x' | 'y' | 'z' => 8.0,
        'e' | 'p' | 'b' | 'g' | 'q' => 9.0,
        'm' | 'w' => 11.0,
        'L' => 7.0,
        'A' | 'B' | 'E' | 'F' | 'J' | 'K' | 'P' | 'R' | 'S' | 'X' | 'Y' | 'Z' => 9.0,
        'C' | 'D' | 'G' | 'H' | 'N' | 'T' | 'U' | 'V' => 10.0,
        'O' | 'Q' => 11.0,
        'M' => 12.0,
        'W' => 14.0,
        _ => 8.0,
    }).sum::<f32>() + 20.0
}

pub(crate) fn frappe_js_property_block<'a>(text: &'a str, property: &str, open: char, close: char) -> Option<String> {
    let property_index = text.find(property)?;
    let colon = text[property_index + property.len()..].find(':')? + property_index + property.len();
    let mut start = colon + 1;
    while text.as_bytes().get(start).is_some_and(|byte| byte.is_ascii_whitespace()) {
        start += 1;
    }
    frappe_js_balanced_block(text, start, open, close).map(|(body, _)| body)
}

pub(crate) fn frappe_parse_list_js(meta: &serde_json::Value) -> FrappeListJsConfig {
    let js = meta.get("__list_js").and_then(|value| value.as_str()).unwrap_or_default();
    let mut config = FrappeListJsConfig {
        add_fields: Vec::new(),
        filters: Vec::new(),
        formatters: std::collections::HashMap::new(),
        renames: std::collections::HashMap::new(),
    };
    if js.trim().is_empty() {
        return config;
    }
    if let Some(array) = frappe_js_property_block(js, "add_fields", '[', ']') {
        if let Ok(quoted) = regex::Regex::new(r#"["']([^"']+)["']"#) {
            config.add_fields = quoted.captures_iter(&array).filter_map(|capture| capture.get(1).map(|value| value.as_str().to_owned())).collect();
        }
    }
    if let Some(array) = frappe_js_property_block(js, "filters", '[', ']') {
        if let Ok(filter_re) = regex::Regex::new(r#"\[\s*["']([^"']+)["']\s*,\s*["']([^"']+)["']\s*,\s*(?:["']([^"']*)["']|(-?\d+(?:\.\d+)?))\s*\]"#) {
            config.filters = filter_re
                .captures_iter(&array)
                .map(|capture| {
                    let value = capture.get(3).or_else(|| capture.get(4)).map(|value| value.as_str()).unwrap_or_default().to_owned();
                    (capture[1].to_owned(), capture[2].to_owned(), value)
                })
                .collect();
        }
    }
    if let Some(formatters) = frappe_js_property_block(js, "formatters", '{', '}') {
        if let Ok(function_re) = regex::Regex::new(r#"([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*(?:function\s*)?\([^)]*\)\s*\{"#) {
            for capture in function_re.captures_iter(&formatters) {
                let end = capture.get(0).map(|value| value.end()).unwrap_or_default();
                if let Some((body, _)) = frappe_js_balanced_block(&formatters, end.saturating_sub(1), '{', '}') {
                    config.formatters.insert(capture[1].to_owned(), body);
                }
            }
        }
    }
    if let Ok(rename_start_re) = regex::Regex::new(r#"(?:const|let|var)\s+renames\s*=\s*\{"#) {
        if let Some(found) = rename_start_re.find(js) {
            if let Some((object, _)) = frappe_js_balanced_block(js, found.end().saturating_sub(1), '{', '}') {
                if let Ok(entry_re) = regex::Regex::new(r#"([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*__\(["']([^"']+)["']\)"#) {
                    for capture in entry_re.captures_iter(&object) {
                        config.renames.insert(capture[1].to_owned(), capture[2].to_owned());
                    }
                }
            }
        }
    }
    config
}

pub(crate) fn frappe_execute_list_formatter(body: &str, value: Option<&serde_json::Value>, doc: &serde_json::Value) -> Option<serde_json::Value> {
    let mut locals = std::collections::HashMap::new();
    locals.insert("value".to_owned(), value.cloned().unwrap_or(serde_json::Value::Null));
    if let Ok(declaration_re) = regex::Regex::new(r#"(?m)(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*([^;]+);"#) {
        for capture in declaration_re.captures_iter(body) {
            if let Some(evaluated) = frappe_eval_js_subset(&capture[2], doc, &locals) {
                locals.insert(capture[1].to_owned(), evaluated);
            }
        }
    }
    if let Ok(map_re) = regex::Regex::new(r#"(?s)return\s*\{(.*?)\}\s*\[\s*value\s*\]\s*;"#) {
        if let Some(capture) = map_re.captures(body) {
            let key = frappe_compare_text(value);
            if let Ok(entry_re) = regex::Regex::new(r#"(?s)["']?([^"':]+)["']?\s*:\s*([^,}]+)"#) {
                for entry in entry_re.captures_iter(&capture[1]) {
                    if entry[1].trim() == key {
                        return frappe_eval_js_subset(entry[2].trim(), doc, &locals);
                    }
                }
            }
            return None;
        }
    }
    if let Ok(if_re) = regex::Regex::new(r#"(?s)if\s*\((.*?)\)\s*return\s+([^;]+);"#) {
        for capture in if_re.captures_iter(body) {
            let condition = frappe_eval_js_subset(&capture[1], doc, &locals).unwrap_or(serde_json::Value::Bool(false));
            if frappe_js_truthy(&condition) {
                return frappe_eval_js_subset(&capture[2], doc, &locals);
            }
        }
    }
    if let Ok(return_re) = regex::Regex::new(r#"(?s)return\s+([^;]+);"#) {
        if let Some(capture) = return_re.captures_iter(body).last() {
            return frappe_eval_js_subset(&capture[1], doc, &locals);
        }
    }
    None
}

pub(crate) fn frappe_list_definition(meta: &serde_json::Value) -> Vec<(String, String, bool, bool, f32)> {
    let fields = frappe_fields(meta);
    let title_field = meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("name");
    let mut selected: Vec<(String, String, bool, bool, f32)> = Vec::new();
    if title_field != "name" {
        if let Some(field) = fields.iter().find(|field| {
            field.get("fieldname").and_then(|value| value.as_str()) == Some(title_field)
        }) {
            selected.push((
                title_field.to_owned(),
                field
                    .get("label")
                    .and_then(|value| value.as_str())
                    .unwrap_or(title_field)
                    .to_owned(),
                false,
                false,
                0.0,
            ));
        }
    }
    if selected.is_empty() {
        selected.push(("name".to_owned(), "ID".to_owned(), false, false, 0.0));
    }
    let has_indicator = frappe_boolish(meta.get("is_submittable"))
        || fields.iter().any(|field| {
            matches!(
                field.get("fieldname").and_then(|value| value.as_str()),
                Some("enabled" | "disabled" | "status")
            )
        });
    if has_indicator {
        selected.push(("_status".to_owned(), "Status".to_owned(), false, false, 0.0));
    }
    for field in fields {
        if !frappe_boolish(field.get("in_list_view")) {
            continue;
        }
        let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else {
            continue;
        };
        if matches!(fieldname, "name" | "status" | "docstatus")
            || selected
                .iter()
                .any(|(existing, _, _, _, _)| existing == fieldname)
        {
            continue;
        }
        let fieldtype = field
            .get("fieldtype")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        selected.push((
            fieldname.to_owned(),
            field
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or(fieldname)
                .to_owned(),
            matches!(fieldtype, "Currency" | "Float" | "Int" | "Percent"),
            fieldtype == "Currency",
            frappe_metadata_width(field),
        ));
    }
    let hide_name_column = meta
        .get("__list_js")
        .and_then(|value| value.as_str())
        .map(|js| {
            js.find("hide_name_column")
                .map(|position| {
                    let window = &js[position..js.len().min(position + 60)];
                    window
                        .split(&[':', ',', ' ', '\n'][..])
                        .skip(1)
                        .next()
                        .map(|token| token.trim() == "true")
                        .unwrap_or(false)
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if title_field != "name"
        && !hide_name_column
        && !selected
            .iter()
            .any(|(existing, _, _, _, _)| existing == "name")
    {
        selected.push(("name".to_owned(), "ID".to_owned(), false, false, 0.0));
    }
    selected
}



pub(crate) fn frappe_currency_code_for_field(
    defaults: &crate::SysDefaults,
    boot: Option<&serde_json::Value>,
    document: &serde_json::Value,
    meta: &serde_json::Value,
    fieldname: &str,
) -> String {
    let default_currency = if defaults.default_currency.trim().is_empty() {
        &defaults.currency_symbol
    } else {
        &defaults.default_currency
    };
    let options = super::boot::frappe_currency_options(meta, fieldname);
    super::boot::frappe_currency_code(boot, document, document, options, default_currency).to_owned()
}

fn frappe_list_numeric_value(value: Option<&serde_json::Value>) -> Option<f64> {
    value.and_then(|entry| entry.as_f64()).or_else(|| {
        value
            .and_then(|entry| entry.as_str())
            .and_then(|text| text.trim().replace(',', "").parse::<f64>().ok())
    })
}

pub(crate) fn frappe_list_scalar_text_with_type(
    value: Option<&serde_json::Value>,
    fieldtype: &str,
    precision: usize,
    currency_code: &str,
    defaults: &crate::SysDefaults,
) -> String {
    if matches!(fieldtype, "Currency" | "Float" | "Int" | "Percent" | "Duration") {
        if let Some(number) = frappe_list_numeric_value(value) {
            return match fieldtype {
                "Currency" => crate::format::format_currency(
                    number,
                    if currency_code.trim().is_empty() { None } else { Some(currency_code) },
                    defaults,
                ),
                "Percent" => format!("{}%", crate::format::format_number(number, precision, defaults)),
                "Int" => crate::format::format_number(number.round(), 0, defaults),
                "Duration" => crate::format::format_number(number, precision, defaults),
                _ => crate::format::format_number(number, precision, defaults),
            };
        }
    }
    let text = frappe_scalar_text(value, false);
    match fieldtype {
        "Date" if !text.is_empty() => crate::format::format_date(&text, defaults),
        "Datetime" if text.len() >= 10 => {
            let date = crate::format::format_date(&text[..10], defaults);
            if text.len() >= 16 { format!("{} {}", date, &text[11..16]) } else { date }
        }
        _ => text,
    }
}


pub(crate) fn frappe_field_label(meta: &serde_json::Value, fieldname: &str) -> String {
    match fieldname {
        "creation" => return "Created On".to_owned(),
        "modified" => return "Last Updated On".to_owned(),
        "name" => return "ID".to_owned(),
        _ => {}
    }
    if let Some(label) = frappe_fields(meta)
        .iter()
        .find(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname))
        .and_then(|field| field.get("label").and_then(|value| value.as_str()))
        .filter(|label| !label.trim().is_empty())
    {
        return label.to_owned();
    }
    fieldname
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut characters = part.chars();
            match characters.next() {
                Some(first) => first.to_uppercase().collect::<String>() + characters.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}



fn frappe_list_indicator_theme(text: &str) -> &'static str {
    if ["Overdue", "Return", "Credit Note Issued", "Failed"].iter().any(|word| text.contains(word)) {
        return "red";
    }
    if ["Unpaid", "Partially Paid", "Pending", "Review"].iter().any(|word| text.contains(word)) {
        return "amber";
    }
    if ["Paid", "Completed", "Approved", "Active"].iter().any(|word| text.contains(word)) {
        return "green";
    }
    frappe_indicator_theme(text)
}

pub(crate) fn sync_workspace_sidebar_active(app: &AppWindow, module: &str) {
    if module.trim().is_empty() {
        return;
    }
    let model = app.get_workspace_sidebar_items();
    let mut items = Vec::new();
    for index in 0..model.row_count() {
        if let Some(mut item) = model.row_data(index) {
            item.active = item.module.as_str().eq_ignore_ascii_case(module)
                || item.label.as_str().eq_ignore_ascii_case(module)
                || item.name.as_str().eq_ignore_ascii_case(module);
            items.push(item);
        }
    }
    if items.iter().any(|item| item.active) {
        app.set_workspace_sidebar_items(slint_model(items));
    }
}

type ListDefinition = Vec<(String, String, bool, bool, f32)>;

#[derive(Clone, PartialEq)]
pub(super) struct ListRequest {
    doctype: String,
    route_filters: Option<Vec<serde_json::Value>>,
    filters: HashMap<String, String>,
    preferences: Option<ListPreferences>,
    default_page_size: usize,
}

#[derive(PartialEq)]
struct LoadedList {
    preferences: ListPreferences,
    definition: ListDefinition,
    list_js: FrappeListJsConfig,
    keys: Vec<serde_json::Value>,
    values: Vec<serde_json::Value>,
    link_titles: HashMap<(String, String), String>,
    base_filter_count: usize,
    total_count: Option<i64>,
}

pub(super) struct CachedListPage {
    request: ListRequest,
    page: std::sync::Arc<LoadedList>,
    loaded: std::time::Instant,
}

pub(super) struct ListGrid {
    page: std::sync::Arc<LoadedList>,
    meta: serde_json::Value,
    tz_offset: i64,
    comment_icon: slint::Image,
    like_icon: slint::Image,
    selected: HashSet<String>,
}

pub(super) fn toggle_list_selection(app: &AppWindow, state: &mut PilotState, name: Option<&str>) {
    let Some(grid) = state.desk_loads.list_grid.as_mut() else {
        return;
    };
    let Some(name_index) = grid.page.keys.iter().position(|key| key == "name") else {
        return;
    };
    let names = grid.page.values.iter().filter_map(|row| row.get(name_index)?.as_str());
    if let Some(name) = name {
        if !grid.selected.remove(name) {
            grid.selected.insert(name.to_owned());
        }
    } else if grid.selected.len() == grid.page.values.len() {
        grid.selected.clear();
    } else {
        grid.selected = names.map(str::to_owned).collect();
    }
    let model = app.get_frappe_list_rows();
    for (index, mut row) in model.iter().enumerate() {
        let selected = grid.selected.contains(row.name.as_str());
        if selected != row.selected {
            row.selected = selected;
            model.set_row_data(index, row);
        }
    }
    app.set_frappe_all_rows_selected(grid.selected.len() == grid.page.values.len());
}

pub(super) fn sync_list_window(app: &AppWindow, state: &PilotState) {
    let Some(grid) = state.desk_loads.list_grid.as_ref() else {
        app.set_frappe_list_row_count(0);
        app.set_frappe_all_rows_selected(false);
        app.set_frappe_list_rows(slint_model(Vec::new()));
        return;
    };
    let (first, size) = state.desk_loads.list_window.unwrap_or((0, 24));
    let count = grid.page.values.len();
    let first = first.min(count.saturating_sub(size));
    let rows = project_list_window(grid, &state.sysdefaults, state.frappe_boot.as_ref(), first, size);
    app.set_frappe_list_row_count(count as i32);
    app.set_frappe_all_rows_selected(count > 0 && grid.selected.len() == count);
    app.set_frappe_list_rows(slint_model(rows));
}

enum BrowserData {
    List(LoadedList),
    Tree(super::tree::LoadedTree),
    Single,
}

fn list_group_by_fields(user_settings: Option<&serde_json::Value>) -> Vec<String> {
    let Some(configured) = user_settings.and_then(|settings| settings.get("group_by_fields")) else {
        return vec!["owner".into(), "assigned_to".into()];
    };
    let mut fields = Vec::new();
    for field in configured.as_array().into_iter().flatten().filter_map(serde_json::Value::as_str) {
        if !fields.iter().any(|existing| existing == field) {
            fields.push(field.to_owned());
        }
    }
    fields
}

#[derive(Clone, PartialEq)]
struct ListPreferences {
    saved_filters: Option<Vec<serde_json::Value>>,
    layout_columns: Option<Vec<serde_json::Value>>,
    sort_field: String,
    sort_ascending: bool,
    page_size: usize,
    limit: usize,
    group_by_fields: Vec<String>,
}

impl ListPreferences {
    fn restore(
        client: &ErpClient,
        user_settings: Option<serde_json::Map<String, serde_json::Value>>,
        doctype: &str,
        metadata: &serde_json::Value,
        meta: &serde_json::Value,
        list_settings: &serde_json::Value,
        list_js: &FrappeListJsConfig,
        page_size: usize,
        has_route_filters: bool,
    ) -> Self {
        let user_settings = user_settings.map(serde_json::Value::Object)
            .or_else(|| frappe_user_settings(metadata));
        let settings = user_settings.as_ref().and_then(|settings| settings.get("List"));
        // Frappe starts each new list view at the screen-size default.
        // In-view page size changes still live in ListPreferences and route history.
        let layout = if has_route_filters {
            None
        } else {
            settings.and_then(|list| list["active_layout_name"].as_str())
                .filter(|name| !name.is_empty() && *name != "default_layout")
                .and_then(|name| retry_when_busy(|| client.get_document("List Filter", name)).ok())
                .filter(|layout| layout["reference_doctype"].as_str() == Some(doctype))
        };
        let mut saved_filters = settings.and_then(|list| list["filters"].as_array())
            .map(|rows| validated_list_filters(rows, metadata, meta))
            .unwrap_or_else(|| list_js.filters.iter()
                .map(|(field, operator, value)| serde_json::json!([doctype, field, operator, value]))
                .collect());
        if let Some(layout) = layout.as_ref() {
            saved_filters = list_json_rows(&layout["filters"])
                .map(|rows| validated_list_filters(&rows, metadata, meta)).unwrap_or_default();
        } else if saved_filters.is_empty() && frappe_truthy(meta.get("is_large_table"))
            && !frappe_truthy(list_settings.get("disable_automatic_recency_filters"))
        {
            saved_filters.push(serde_json::json!([doctype, "creation", "Timespan", "last 90 days"]));
        }
        let sort_setting = |layout_key: &str, default_key: &str| match layout.as_ref() {
            Some(layout) => layout[layout_key].as_str(),
            None => settings.and_then(|list| list[default_key].as_str()),
        };
        let group_by_fields = list_group_by_fields(user_settings.as_ref());
        Self {
            saved_filters: Some(saved_filters),
            layout_columns: layout.as_ref().map(|layout| list_json_rows(&layout["columns"]).unwrap_or_default()),
            sort_field: sort_setting("sort_field", "sort_by")
                .filter(|field| !field.is_empty())
                .or_else(|| meta["sort_field"].as_str().filter(|field| !field.is_empty()))
                .unwrap_or("creation").to_owned(),
            sort_ascending: sort_setting("sort_order", "sort_order")
                .filter(|order| !order.is_empty())
                .or_else(|| meta["sort_order"].as_str())
                .is_some_and(|order| order.eq_ignore_ascii_case("asc")),
            page_size,
            limit: page_size,
            group_by_fields,
        }
    }

    fn apply(&self, state: &mut PilotState, doctype: &str) {
        state.frappe_list_preferences_doctype = doctype.to_owned();
        state.frappe_list_saved_filters.clone_from(&self.saved_filters);
        state.frappe_list_layout_columns.clone_from(&self.layout_columns);
        state.frappe_sort_field.clone_from(&self.sort_field);
        state.frappe_sort_ascending = self.sort_ascending;
        state.frappe_page_size = self.page_size;
        state.frappe_limit = self.limit;
        state.frappe_list_group_by_fields.insert(doctype.to_owned(), self.group_by_fields.clone());
    }
}

fn validated_list_filters(
    rows: &[serde_json::Value],
    metadata: &serde_json::Value,
    meta: &serde_json::Value,
) -> Vec<serde_json::Value> {
    const STANDARD_FIELDS: &[&str] = &[
        "name", "owner", "creation", "modified", "modified_by", "docstatus", "idx",
        "_user_tags", "_comments", "_assign", "_liked_by",
    ];
    let fields = frappe_fields(meta);
    let child_doctypes = fields.iter().filter_map(|field| {
        matches!(field["fieldtype"].as_str(), Some("Table" | "Table MultiSelect"))
            .then(|| field["options"].as_str()).flatten()
    }).collect::<Vec<_>>();
    let mut seen = std::collections::HashSet::new();
    rows.iter().filter(|row| {
        let (Some(doctype), Some(name)) = (row[0].as_str(), row[1].as_str()) else {
            return false;
        };
        let matches = |field: &serde_json::Value| field["fieldname"].as_str() == Some(name);
        let valid = STANDARD_FIELDS.contains(&name) || fields.iter().any(matches)
            || (child_doctypes.contains(&doctype)
                && frappe_root_meta(metadata, doctype)
                    .is_some_and(|child| frappe_fields(&child).iter().any(matches)));
        valid && seen.insert((doctype, name))
    }).cloned().collect()
}

pub(crate) enum ListPreferenceChange {
    Filters,
    Sort,
}

pub(crate) fn save_list_preferences(app: &AppWindow, state: &mut PilotState, change: ListPreferenceChange) {
    let doctype = active_frappe_doctype(state).to_owned();
    if state.frappe_list_preferences_doctype != doctype || app.get_current_screen() != 5
        || state.frappe_list_layout_columns.is_some()
    {
        return;
    }
    let filters = if matches!(change, ListPreferenceChange::Filters) && state.frappe_list_route_filters.is_none() {
        state.frappe_metadata.get(&doctype).and_then(|metadata| {
            let meta = frappe_root_meta(metadata, &doctype)?;
            let list_js = frappe_parse_list_js(&meta);
            Some(list_query_filters(
                &doctype,
                &meta,
                &list_js,
                state.frappe_list_saved_filters.as_ref(),
                &state.frappe_filters,
            ).0)
        })
    } else {
        None
    };
    let Some(client) = live_erp_client(state) else { return };
    let result = retry_when_busy(|| client.get_user_settings(&doctype)).and_then(|mut settings| {
        let mut list = settings.remove("List").and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        match change {
            ListPreferenceChange::Sort => {
                list.insert("sort_by".into(), serde_json::json!(state.frappe_sort_field));
                list.insert("sort_order".into(), serde_json::json!(if state.frappe_sort_ascending { "asc" } else { "desc" }));
            }
            ListPreferenceChange::Filters => {
                let Some(filters) = &filters else { return Ok(()) };
                list.insert("filters".into(), serde_json::json!(filters));
            }
        }
        client.save_user_settings(&doctype, &serde_json::Map::from_iter([
            ("List".to_owned(), serde_json::Value::Object(list)),
        ]))
    });
    if let Err(error) = result {
        app.set_status_text(format!("Could not save {doctype} list preferences: {error}").into());
    } else {
        // Saved changes supersede cached pages loaded from the shared defaults.
        state.desk_loads.list_pages.clear();
        if filters.is_some() {
            state.frappe_list_saved_filters = filters;
        }
    }
}

pub(crate) fn list_query_filters(
    doctype: &str,
    meta: &serde_json::Value,
    list_js: &FrappeListJsConfig,
    defaults: Option<&Vec<serde_json::Value>>,
    edits: &HashMap<String, String>,
) -> (Vec<serde_json::Value>, usize) {
    let mut filters = defaults
        .cloned().unwrap_or_else(|| list_js.filters.iter()
            .map(|(field, operator, value)| serde_json::json!([doctype, field, operator, value]))
            .collect());
    filters.retain(|row| {
        row[0].as_str() != Some(doctype)
            || !row[1].as_str().is_some_and(|key| edits.contains_key(key))
    });
    let base_count = filters.len();
    let mut edits = edits.iter().collect::<Vec<_>>();
    edits.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    for (key, value) in edits {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let Some(kind) = (if key == "name" { Some("Data") } else {
            frappe_fields(meta).iter().find(|field| field["fieldname"].as_str() == Some(key))
                .and_then(|field| field["fieldtype"].as_str())
        }) else { continue };
        let (op, value) = match kind {
            "Check" => ("=", serde_json::json!(i32::from(value == "1"))),
            "Select" | "Link" | "Dynamic Link" | "Date" | "Datetime" | "Time" |
            "Int" | "Long Int" | "Float" | "Currency" | "Percent" => ("=", serde_json::json!(value)),
            _ => ("like", serde_json::json!(format!("%{value}%"))),
        };
        filters.push(serde_json::json!([doctype, key, op, value]));
    }
    (filters, base_count)
}

pub(crate) fn clear_list_filters(app: &AppWindow, state: &mut PilotState) {
    state.frappe_filter.clear();
    state.frappe_filters.clear();
    state.frappe_list_saved_filters = Some(Vec::new());
    state.frappe_list_route_filters = None;
    state.frappe_limit = state.frappe_page_size;
    app.set_frappe_list_scroll_y(0.0);
    save_list_preferences(app, state, ListPreferenceChange::Filters);
    refresh_frappe_list(app, state);
}

pub(crate) fn change_list_sort(app: &AppWindow, state: &mut PilotState, field: &str) {
    if field.is_empty() || state.frappe_sort_field == field {
        state.frappe_sort_ascending = !state.frappe_sort_ascending;
    } else {
        state.frappe_sort_field = field.to_owned();
    }
    state.frappe_limit = state.frappe_page_size;
    app.set_frappe_list_scroll_y(0.0);
    save_list_preferences(app, state, ListPreferenceChange::Sort);
    refresh_frappe_list(app, state);
}

pub(crate) fn refresh_frappe_list(app: &AppWindow, state: &mut PilotState) {
    state.desk_loads.group_by.bump();
    refresh_frappe_browser(app, state, false);
}

pub(crate) fn expand_frappe_tree(app: &AppWindow, state: &mut PilotState, expand: bool) {
    if !expand {
        state.frappe_tree_expanded.clear();
    }
    refresh_frappe_browser(app, state, expand);
}

fn refresh_frappe_browser(app: &AppWindow, state: &mut PilotState, expand_all: bool) {
    let doctype = active_frappe_doctype(state).to_owned();
    let screen = app.get_current_screen();
    // A few write actions also request an off-screen list refresh. Returning to
    // the route fetches current rows and avoids replacing the current form shell.
    if !matches!(screen, 5 | 7) {
        return;
    }
    app.set_frappe_doctype_title(doctype.clone().into());
    app.set_frappe_active_view("list".into());
    app.set_frappe_list_error_message("".into());
    app.set_frappe_tree_loading(screen == 7);
    app.set_frappe_tree_error_message("".into());
    let Some(client) = state.erp_client.clone() else {
        show_browser_error(app, "ERP login failed while loading list data.");
        return;
    };
    let metadata = state.frappe_metadata.get(&doctype);
    let height = app.window().size().to_logical(app.window().scale_factor()).height;
    let include_disabled = app.get_frappe_tree_include_disabled();
    let request = ListRequest {
        doctype: doctype.clone(),
        default_page_size: if height > 1180.0 { 100 } else { 20 },
        route_filters: state.frappe_list_route_filters.clone(),
        filters: state.frappe_filters.clone(),
        preferences: (state.frappe_list_preferences_doctype == doctype).then(|| ListPreferences {
            saved_filters: state.frappe_list_saved_filters.clone(),
            layout_columns: state.frappe_list_layout_columns.clone(),
            sort_field: state.frappe_sort_field.clone(),
            sort_ascending: state.frappe_sort_ascending,
            page_size: state.frappe_page_size,
            limit: state.frappe_limit,
            group_by_fields: state.frappe_list_group_by_fields.get(&doctype).cloned()
                .unwrap_or_else(|| list_group_by_fields(None)),
        }),
    };
    let cached = (screen == 5).then(|| state.desk_loads.list_pages.iter().rev().find(|entry| {
        entry.request.doctype == request.doctype
            && entry.request.default_page_size == request.default_page_size
            && entry.request.route_filters == request.route_filters
            && entry.request.filters == request.filters
            && match &request.preferences {
                Some(preferences) => preferences == &entry.page.preferences,
                None => entry.request.preferences.is_none(),
            }
    })).flatten()
        .map(|page| (page.page.clone(), page.loaded));
    let mut shown = None;
    if let Some((page, loaded)) = cached {
        if let Some(meta) = metadata.and_then(|payload| super::boot::frappe_root_meta_ref(payload, &doctype)) {
            if !state.desk_loads.rendered_list.as_ref().is_some_and(|rendered| rendered == &request) {
                let meta = meta.clone();
                let boot = state.frappe_boot.clone();
                apply_browser_chrome(app, state, &doctype, &meta, boot.as_ref());
                apply_frappe_list(app, state, &doctype, &meta, boot.as_ref(), page.clone());
            }
            state.desk_loads.rendered_list = Some(request.clone());
            restore_list_scroll(app, state);
            app.set_frappe_list_loading(false);
            crate::runtime::perf_trace::data_applied(app.window());
            if loaded.elapsed() < std::time::Duration::from_secs(10) {
                state.desk_loads.list.bump();
                return;
            }
            shown = Some(page);
        }
    }
    // A warm return to an already-rendered list needs neither a boot nor a
    // metadata copy. Take owned snapshots only for the worker that uses them.
    let metadata = state.frappe_metadata.get(&doctype).cloned();
    let boot = state.frappe_boot.clone();
    let known_paths = state.frappe_icon_sprites.keys().cloned().collect::<Vec<_>>();
    let expanded = (!expand_all).then(|| state.frappe_tree_expanded.clone());
    if shown.is_none() {
        state.desk_loads.rendered_list = None;
        state.frappe_list_fields.clear();
        app.set_frappe_list_loading(true);
        state.desk_loads.list_grid = None;
        sync_list_window(app, state);
    }
    let load_request = request.clone();
    let target = doctype.clone();
    let write_revision = state.desk_loads.write_revision;
    super::integration::spawn_desk_load(
        app,
        &state.desk_loads.list,
        move || load_browser_route(&client, &target, metadata, boot, BrowserRouteRequest {
            screen, list: &load_request, expanded: expanded.as_deref(), include_disabled, known_paths: &known_paths,
        }),
        move |app, state, desk, result: Result<LoadedBrowserRoute, String>| match result {
            Ok(LoadedBrowserRoute { metadata, meta, boot, sprites, data, stale_metadata }) => {
                if stale_metadata {
                    super::route_cache::revalidate_metadata(app, state, doctype.clone(), metadata.clone());
                }
                state.frappe_metadata.insert(doctype.clone(), metadata);
                if state.frappe_boot.is_none() {
                    state.frappe_boot = boot;
                }
                if !sprites.is_empty() {
                    state.frappe_icon_cache.clear();
                    state.frappe_icon_sprites.extend(sprites);
                }
                let boot = state.frappe_boot.clone();
                match data {
                    BrowserData::Single => {
                        app.set_frappe_list_loading(false);
                        app.set_frappe_tree_loading(false);
                        super::integration::open_single_form(app, state, desk, doctype);
                        return;
                    }
                    BrowserData::Tree(tree) => {
                        apply_browser_chrome(app, state, &doctype, &meta, boot.as_ref());
                        if desk.router.current() == &(Route::List { doctype: doctype.clone() }) {
                            desk.router.replace_current(Route::Tree { doctype });
                            apply_router_route(app, desk.router.current(), desk.router.can_go_back(), desk.router.can_go_forward());
                        }
                        super::tree::apply_frappe_tree(app, tree);
                        if expand_all {
                            state.frappe_tree_expanded = app.get_frappe_tree_nodes().iter()
                                .filter(|node| node.expandable && node.expanded && !node.is_root)
                                .map(|node| node.value.to_string()).collect();
                        }
                    }
                    BrowserData::List(list) => {
                        let page = match shown {
                            Some(previous) if *previous == list => previous,
                            _ => {
                                apply_browser_chrome(app, state, &doctype, &meta, boot.as_ref());
                                let page = std::sync::Arc::new(list);
                                apply_frappe_list(app, state, &doctype, &meta, boot.as_ref(), page.clone());
                                page
                            }
                        };
                        restore_list_scroll(app, state);
                        state.desk_loads.rendered_list = Some(request.clone());
                        let pages = &mut state.desk_loads.list_pages;
                        pages.retain(|item| item.request != request);
                        if pages.len() >= 4 { pages.pop_front(); }
                        if state.desk_loads.write_revision == write_revision && page.values.len() <= 100 {
                            pages.push_back(CachedListPage { request, page, loaded: std::time::Instant::now() });
                        }
                    },
                }
                app.set_frappe_list_loading(false);
                app.set_frappe_tree_loading(false);
                crate::runtime::perf_trace::data_applied(app.window());
            }
            Err(error) if shown.is_some() => app.set_status_text(error.into()),
            Err(error) => show_browser_error(app, &error),
        },
    );
}

struct BrowserRouteRequest<'a> {
    screen: i32,
    list: &'a ListRequest,
    expanded: Option<&'a [String]>,
    include_disabled: bool,
    known_paths: &'a [String],
}

struct LoadedBrowserRoute {
    metadata: serde_json::Value,
    meta: serde_json::Value,
    boot: Option<serde_json::Value>,
    sprites: HashMap<String, String>,
    data: BrowserData,
    stale_metadata: bool,
}

fn load_browser_route(
    client: &ErpClient,
    target: &str,
    metadata: Option<serde_json::Value>,
    boot: Option<serde_json::Value>,
    request: BrowserRouteRequest<'_>,
) -> Result<LoadedBrowserRoute, String> {
    let (metadata, boot) = std::thread::scope(|scope| {
        let boot = scope.spawn(|| super::boot::route_boot(client, boot));
        let metadata = super::route_cache::load_metadata(client, target, metadata);
        (metadata, boot.join().expect("Desk boot request"))
    });
    let (metadata, stale_metadata) = metadata
        .map_err(|error| format!("Could not load {target} metadata: {error}"))?;
    let meta = frappe_root_meta(&metadata, target)
        .ok_or_else(|| format!("DocType metadata for {target} is incomplete."))?;
    let (data, sprites) = std::thread::scope(|scope| {
        let sprites = scope.spawn(|| super::boot::load_route_sprites(client, boot.as_ref(), &meta, target, request.known_paths));
        let data = if frappe_boolish(meta.get("issingle")) {
            Ok(BrowserData::Single)
        } else if request.screen == 7 || (request.list.route_filters.is_none() && frappe_meta_is_tree_view(&metadata, &meta)) {
            Ok(BrowserData::Tree(super::tree::load_frappe_tree(client, &meta, target, request.expanded, request.include_disabled)))
        } else {
            load_frappe_list(client, target, &metadata, &meta, boot.as_ref(), request.list).map(BrowserData::List)
        };
        (data, sprites.join().expect("Desk icon sprite requests"))
    });
    Ok(LoadedBrowserRoute { metadata, meta, boot, sprites, data: data?, stale_metadata })
}

fn restore_list_scroll(app: &AppWindow, state: &mut PilotState) {
    if let Some(scroll_y) = state.desk_loads.list_scroll_to_restore.take() {
        app.set_frappe_list_scroll_y(scroll_y as f32);
    }
}

fn show_browser_error(app: &AppWindow, error: &str) {
    app.set_status_text(error.into());
    app.set_frappe_list_error_message(error.into());
    app.set_frappe_tree_error_message(error.into());
    app.set_frappe_list_loading(false);
    app.set_frappe_tree_loading(false);
}

fn list_json_rows(value: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    value.as_array().cloned().or_else(|| serde_json::from_str(value.as_str()?).ok())
}

fn list_definition_with_settings(
    meta: &serde_json::Value,
    settings: &serde_json::Value,
    layout_columns: Option<&[serde_json::Value]>,
) -> ListDefinition {
    let mut columns = frappe_list_definition(meta);
    if let Some(fields) = layout_columns.filter(|fields| !fields.is_empty()) {
        return fields.iter().take(50).filter_map(|field| {
            let name = field["fieldname"].as_str()?;
            let name = if name == "status_field" { "_status" } else { name };
            let mut column = columns.iter().find(|column| column.0 == name).cloned()
                .or_else(|| {
                    if name == "_status" { return None; }
                    let docfield = frappe_fields(meta).iter().find(|df| df["fieldname"] == name);
                    let label = docfield.and_then(|df| df["label"].as_str())
                        .or_else(|| field["label"].as_str()).unwrap_or(name);
                    let fieldtype = docfield.and_then(|df| df["fieldtype"].as_str()).unwrap_or_default();
                    Some((name.to_owned(), label.to_owned(), matches!(fieldtype, "Float" | "Int" | "Currency" | "Percent"), fieldtype == "Currency", 0.0))
                })?;
            if let Some(width) = field["width"].as_f64().filter(|width| *width > 0.0) {
                column.4 = width as f32;
            }
            Some(column)
        }).collect();
    }
    let Some(fields) = list_json_rows(&settings["fields"]).filter(|fields| !fields.is_empty()) else {
        return columns;
    };
    let mut subject = columns.remove(0);
    if let Some(width) = fields.iter().find(|field| field["fieldname"] == subject.0)
        .and_then(|field| field["width"].as_f64()).filter(|width| *width > 0.0)
    {
        subject.4 = width as f32;
    }
    let has_id_column = columns.last().is_some_and(|column| column.0 == "name");
    let id_column = if has_id_column { columns.pop() } else { None };
    let mut selected = vec![subject];
    for field in fields {
        let Some(name) = field["fieldname"].as_str() else { continue };
        let name = if name == "status_field" { "_status" } else { name };
        if let Some(index) = columns.iter().position(|column| column.0 == name) {
            let mut column = columns.remove(index);
            if let Some(width) = field["width"].as_f64().filter(|width| *width > 0.0) {
                column.4 = width as f32;
            }
            selected.push(column);
        }
    }
    selected.extend(id_column);
    selected
}

fn load_frappe_list(
    client: &ErpClient,
    doctype: &str,
    metadata_payload: &serde_json::Value,
    meta: &serde_json::Value,
    boot: Option<&serde_json::Value>,
    request: &ListRequest,
) -> Result<LoadedList, String> {
    let list_js = frappe_parse_list_js(&meta);
    let (list_settings, user_settings) = std::thread::scope(|scope| {
        let user_settings = request.preferences.is_none()
            .then(|| scope.spawn(|| retry_when_busy(|| client.get_user_settings(doctype)).ok()));
        let list_settings = retry_when_busy(|| client.get_method(
            "frappe.desk.listview.get_list_settings", &[("doctype", doctype)],
        )).unwrap_or_default();
        (list_settings, user_settings.and_then(|handle| handle.join().expect("Desk user settings request")))
    });
    let preferences = request.preferences.clone().unwrap_or_else(|| {
        ListPreferences::restore(
            client, user_settings, doctype, metadata_payload, meta, &list_settings, &list_js, request.default_page_size,
            request.route_filters.as_ref().is_some_and(|filters| !filters.is_empty()),
        )
    });
    let mut definition = list_definition_with_settings(meta, &list_settings, preferences.layout_columns.as_deref());
    for (fieldname, label, _, _, _) in &mut definition {
        if let Some(rename) = list_js.renames.get(fieldname) {
            *label = rename.clone();
        }
    }
    let fieldnames = definition
        .iter()
        .filter(|(fieldname, _, _, _, _)| !matches!(fieldname.as_str(), "name" | "_status"))
        .map(|(fieldname, _, _, _, _)| fieldname.clone())
        .collect::<Vec<_>>();
    let mut query_fieldnames = fieldnames.clone();
    // Frappe list views always fetch the standard document fields before adding
    // list-visible business fields. The right-hand activity rail and status
    // indicators are rendered from these metadata fields, not from Doctype-specific logic.
    for standard_field in ["owner", "creation", "modified", "modified_by", "_user_tags", "_assign", "_liked_by", "docstatus", "idx"] {
        if !query_fieldnames.iter().any(|fieldname| fieldname == standard_field) {
            query_fieldnames.push(standard_field.to_owned());
        }
    }
    if definition
        .iter()
        .any(|(fieldname, _, _, _, _)| fieldname == "_status")
    {
        let status_source = if frappe_fields(&meta)
            .iter()
            .any(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some("status"))
        {
            "status"
        } else {
            "docstatus"
        };
        for indicator_field in [status_source, "enabled", "disabled"] {
            if frappe_fields(&meta)
                .iter()
                .any(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(indicator_field))
                && !query_fieldnames
                    .iter()
                    .any(|fieldname| fieldname == indicator_field)
            {
                query_fieldnames.push(indicator_field.to_owned());
            }
        }
    }
    for add_field in &list_js.add_fields {
        if !query_fieldnames.iter().any(|fieldname| fieldname == add_field) {
            query_fieldnames.push(add_field.clone());
        }
    }
    // Frappe resolves per-row currency symbols from the field named in each
    // Currency field's options. A linked lookup is needed only when its
    // amount column is visible.
    for field in frappe_fields(&meta) {
        if field.get("fieldtype").and_then(|value| value.as_str()) != Some("Currency") {
            continue;
        }
        let Some(options) = field.get("options").and_then(|value| value.as_str()) else {
            continue;
        };
        let options = options.trim();
        let source = if let Some((_, lookup)) = options.split_once(':') {
            if !fieldnames.iter().any(|name| field["fieldname"] == name.as_str()) {
                continue;
            }
            let Some((link, _)) = lookup.split_once(':') else { continue };
            link
        } else if options.len() == 3 && options.bytes().all(|byte| byte.is_ascii_uppercase()) {
            continue;
        } else {
            options
        };
        if frappe_fields(&meta).iter().any(|candidate| candidate.get("fieldname").and_then(|value| value.as_str()) == Some(source))
            && !query_fieldnames.iter().any(|fieldname| fieldname == source)
        {
            query_fieldnames.push(source.to_owned());
        }
    }
    let (filters, base_filter_count) = list_query_filters(
        doctype,
        meta,
        &list_js,
        request.route_filters.as_ref().or(preferences.saved_filters.as_ref()),
        &request.filters,
    );
    let query_filters = serde_json::Value::Array(filters);
    let order = if preferences.sort_ascending { "asc" } else { "desc" };
    let mut order_by = format!("{} {order}", preferences.sort_field);
    if !matches!(preferences.sort_field.as_str(), "name" | "creation" | "modified") {
        order_by.push_str(&format!(", name {order}"));
    }
    let link_targets = definition.iter()
        .filter(|(fieldname, _, _, _, _)| fieldname != "_status" && frappe_field_type_and_precision(meta, fieldname).0 == "Link")
        .filter_map(|(fieldname, _, _, _, _)| {
            let target = frappe_fields(meta).iter()
                .find(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname.as_str()))?
                .get("options")?.as_str()?;
            let title_doctypes = boot.and_then(|boot| boot.get("link_title_doctypes")).and_then(|value| value.as_array());
            title_doctypes.is_none_or(|doctypes| doctypes.iter().any(|value| value.as_str() == Some(target)))
                .then(|| (fieldname.clone(), target.to_owned()))
        })
        .collect::<Vec<_>>();
    let (payload, title_fields) = std::thread::scope(|scope| {
        let title_fields = link_targets.iter().map(|(fieldname, target)| {
            scope.spawn(move || link_title_field(client, target).map(|title_field| (fieldname.as_str(), target.as_str(), title_field)))
        }).collect::<Vec<_>>();
        let payload = retry_when_busy(|| {
            client.document_list_raw(
                doctype,
                &query_fieldnames,
                query_filters.clone(),
                0,
                preferences.limit,
                &order_by,
            )
        });
        let title_fields = title_fields.into_iter()
            .filter_map(|handle| handle.join().expect("Desk link title metadata request"))
            .collect::<Vec<_>>();
        (payload, title_fields)
    });
    let payload = payload.map_err(|error| format!("List query failed: {error}"))?;
    let keys = payload
        .get("keys")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let mut values = payload
        .get("values")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let (link_titles, total_count) = std::thread::scope(|scope| {
        // Desk requests a count separately. A short first page already establishes
        // the count without another request.
        let total_count = if preferences.limit <= 1000 && values.len() < preferences.limit {
            None
        } else {
            Some(scope.spawn(|| client.document_count_raw(doctype, query_filters.clone()).ok()))
        };
        let titles = title_fields.iter().filter_map(|(fieldname, target, title_field)| {
            let key_pos = keys.iter().position(|key| key.as_str() == Some(*fieldname))?;
            let mut unique_values = values
                .iter()
                .filter_map(|row| row.as_array().and_then(|cells| cells.get(key_pos)).and_then(|value| value.as_str()).map(|text| text.to_owned()))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>();
            unique_values.sort();
            unique_values.dedup();
            (!unique_values.is_empty()).then(|| scope.spawn(move || link_titles_for(client, fieldname, target, title_field, unique_values)))
        }).collect::<Vec<_>>();
        let link_titles = titles.into_iter()
            .flat_map(|handle| handle.join().expect("Desk link title request"))
            .collect::<HashMap<_, _>>();
        let total_count = match total_count {
            Some(handle) => handle.join().expect("Desk count request"),
            None => Some(values.len() as i64),
        };
        (link_titles, total_count)
    });
    if let Some(name_pos) = keys.iter().position(|key| key.as_str() == Some("name")) {
        values.retain(|row| row.get(name_pos).and_then(|value| value.as_str()).is_some_and(|name| !name.is_empty()));
    } else {
        values.clear();
    }
    Ok(LoadedList { preferences, definition, list_js, keys, values, link_titles, base_filter_count, total_count })
}

// oracle list_view.js rule: original Frappe list views display a linked document's
// title_field only when the target doctype opts in via show_title_field_in_link
// (surfaced in boot as link_title_doctypes); otherwise the raw docname renders.
fn link_title_field(client: &ErpClient, target: &str) -> Option<String> {
    let target_meta_payload = client.doctype_metadata(target).unwrap_or_default();
    let target_meta = target_meta_payload
        .get("docs")
        .and_then(|value| value.as_array())
        .and_then(|docs| docs.first())
        .cloned()
        .or_else(|| target_meta_payload.get("data").cloned())
        .unwrap_or(target_meta_payload);
    if !frappe_boolish(target_meta.get("show_title_field_in_link")) {
        return None;
    }
    target_meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty() && *value != "name")
        .map(str::to_owned)
}

fn link_titles_for(
    client: &ErpClient,
    fieldname: &str,
    target: &str,
    title_field: &str,
    names: Vec<String>,
) -> Vec<((String, String), String)> {
    let value_count = names.len();
    let title_filters = serde_json::json!([[target, "name", "in", names]]);
    let Ok(title_payload) = client.document_list_raw(target, &[title_field.to_owned()], title_filters, 0, value_count, "name asc") else {
        return Vec::new();
    };
    let title_keys = title_payload.get("keys").and_then(|value| value.as_array()).cloned().unwrap_or_default();
    let name_pos = title_keys.iter().position(|key| key.as_str() == Some("name"));
    let title_pos = title_keys.iter().position(|key| key.as_str() == Some(title_field));
    let (Some(name_pos), Some(title_pos)) = (name_pos, title_pos) else {
        return Vec::new();
    };
    title_payload.get("values").and_then(|value| value.as_array()).into_iter().flatten()
        .filter_map(|row| {
            let row = row.as_array()?;
            let raw = row.get(name_pos).and_then(|value| value.as_str()).unwrap_or_default();
            let title = row.get(title_pos).and_then(|value| value.as_str()).unwrap_or_default();
            (!raw.is_empty() && !title.is_empty()).then(|| ((fieldname.to_owned(), raw.to_owned()), title.to_owned()))
        })
        .collect()
}

fn apply_browser_chrome(
    app: &AppWindow,
    state: &mut PilotState,
    doctype: &str,
    meta: &serde_json::Value,
    boot: Option<&serde_json::Value>,
) {
    let metadata_module = meta
        .get("module")
        .and_then(|value| value.as_str())
        .unwrap_or("Desk");
    let module = frappe_shell_for_doctype(boot, &doctype, metadata_module);
    let workspace = frappe_workspace_for_doctype(boot, &module, &doctype);
    state.frappe_active_workspace = workspace.clone();
    app.set_frappe_active_workspace(workspace.clone().into());
    sync_workspace_sidebar_active(app, &workspace);
    app.set_frappe_module_title(frappe_sidebar_title(boot, &module).into());
    app.set_frappe_doctype_title(doctype.clone().into());
    app.set_frappe_add_label(format!("Add {doctype}").into());
    super::integration::page_head::project(app, doctype, meta, boot);
    let sidebar_items = {
        let app_name = frappe_app_for_shell(boot, &module);
        frappe_sidebar_nav_items(boot, &module, &doctype, |icon_name| {
            frappe_icon_image(state, &app_name, icon_name)
        })
    };
    app.set_frappe_dock_items(slint_model(frappe_dock_items(
        boot,
        &module,
        state,
    )));
    let nav_rows = if sidebar_items.is_empty() {
        state
            .frappe_doctypes
            .iter()
            .enumerate()
            .map(|(index, label)| {
                (
                    FrappeNavItem {
                        label: label.clone().into(),
                        active: index == state.frappe_active_doctype,
                        level: 0,
                        section: false,
                        icon: slint::Image::default(),
                    },
                    Some(label.clone()),
                )
            })
            .collect::<Vec<_>>()
    } else {
        sidebar_items
    };
    state.frappe_nav_targets = nav_rows.iter().map(|(_, target)| target.clone()).collect();
    app.set_frappe_nav_items(slint_model(
        nav_rows.into_iter().map(|(item, _)| item).collect(),
    ));
    crate::frappe_apply_list_add_permission(app, frappe_boot_user_can(boot, "can_create", doctype));
}

fn group_by_field_definitions(
    meta: &serde_json::Value,
    configured: &[String],
) -> Vec<crate::FrappeGroupByField> {
    let mut groups = Vec::new();
    for field in configured {
        let (key, label, fieldtype) = match field.as_str() {
            "owner" => ("owner", "Created By".to_owned(), String::new()),
            "assigned_to" => ("assigned_to", "Assigned To".to_owned(), String::new()),
            "tags" => ("tags", "Tags".to_owned(), String::new()),
            key => {
                let Some(docfield) = frappe_fields(meta).iter().find(|field| field["fieldname"].as_str() == Some(key)) else {
                    continue;
                };
                let fieldtype = docfield["fieldtype"].as_str().unwrap_or_default();
                if !matches!(fieldtype, "Select" | "Link" | "Data" | "Int" | "Check") {
                    continue;
                }
                (key, frappe_field_label(meta, key), fieldtype.to_owned())
            }
        };
        if groups.iter().any(|group: &crate::FrappeGroupByField| group.key == key) {
            continue;
        }
        groups.push(crate::FrappeGroupByField { key: key.into(), label: label.into(), fieldtype: fieldtype.into() });
    }
    groups
}

pub(crate) fn open_group_field_editor(app: &AppWindow, state: &PilotState) {
    let doctype = active_frappe_doctype(state);
    let Some(fields) = state.frappe_list_group_by_fields.get(doctype) else { return };
    let Some(meta) = state.frappe_metadata.get(doctype).and_then(|bundle| frappe_root_meta(bundle, doctype)) else { return };
    let keys = frappe_fields(&meta).iter().filter_map(|field| field["fieldname"].as_str())
        .chain(["assigned_to", "owner", "tags"]).map(str::to_owned).collect::<Vec<_>>();
    let choices = group_by_field_definitions(&meta, &keys).into_iter().map(|field| {
        crate::FrappeGroupFieldChoice {
            checked: fields.iter().any(|key| key == field.key.as_str()),
            key: field.key,
            label: field.label,
        }
    }).collect::<Vec<_>>();
    let model = slint_model(choices);
    app.set_frappe_group_editor_choices(model.clone());
    app.set_frappe_group_editor_matches(model);
    app.set_frappe_group_editor_error("".into());
    app.set_frappe_group_editor_open(true);
}

pub(crate) fn save_group_fields(app: &AppWindow, state: &PilotState) {
    if !app.get_frappe_group_editor_open() || app.get_frappe_group_editor_saving() { return; }
    let doctype = active_frappe_doctype(state).to_owned();
    let fields = app.get_frappe_group_editor_choices().iter().filter(|field| field.checked)
        .map(|field| field.key.to_string()).collect::<Vec<_>>();
    if state.frappe_list_group_by_fields.get(&doctype) == Some(&fields) {
        app.set_frappe_group_editor_open(false);
        app.invoke_focus_desk_shortcuts();
        return;
    }
    let Some(client) = state.erp_client.clone().filter(|client| client.username() != "Guest") else {
        app.set_frappe_group_editor_error("Sign in to save quick filters.".into());
        return;
    };
    app.set_frappe_group_editor_saving(true);
    app.set_frappe_group_editor_error("".into());
    let request_doctype = doctype.clone();
    super::integration::spawn_desk_load(app, &state.desk_loads.group_editor, move || {
        let settings = serde_json::Map::from_iter([("group_by_fields".into(), serde_json::json!(fields))]);
        let result = retry_when_busy(|| client.save_user_settings(&request_doctype, &settings))
            .map_err(|error| error.to_string());
        (fields, result)
    }, move |app, state, _, (fields, result)| {
        app.set_frappe_group_editor_saving(false);
        if let Err(error) = result {
            app.set_frappe_group_editor_error(format!("Could not save quick filters: {error}").into());
            return;
        }
        if let Some(meta) = state.frappe_metadata.get(&doctype).and_then(|bundle| frappe_root_meta(bundle, &doctype)) {
            app.set_frappe_group_fields(slint_model(group_by_field_definitions(&meta, &fields)));
        }
        state.frappe_list_group_by_fields.insert(doctype, fields);
        state.desk_loads.list_pages.clear();
        state.desk_loads.list.bump();
        state.desk_loads.group_by.bump();
        if app.get_frappe_list_loading() {
            refresh_frappe_list(app, state);
        }
        app.set_frappe_group_editor_open(false);
        app.invoke_focus_desk_shortcuts();
    });
}

fn group_filter_key(field: &str) -> &str {
    match field {
        "assigned_to" => "_assign",
        "tags" => "_user_tags",
        other => other,
    }
}

pub(crate) fn group_filter_value(filters: &[serde_json::Value], field: &str) -> Option<String> {
    let key = group_filter_key(field);
    filters.iter().find_map(|row| {
        let row = row.as_array()?;
        if row.get(1).and_then(|value| value.as_str()) != Some(key) {
            return None;
        }
        let operator = row.get(2)?.as_str()?;
        let operand = row.get(3)?;
        let pattern = matches!(key, "_assign" | "_user_tags");
        if operator == "is" && key != "_assign" && operand.as_str() == Some("not set") {
            return Some(String::new());
        }
        let selection_operator = if pattern { "like" } else { "=" };
        if operator != selection_operator {
            return None;
        }
        let mut value = match operand {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Null => String::new(),
            other => other.to_string().trim_matches('"').to_owned(),
        };
        if pattern {
            value = value.strip_prefix('%').unwrap_or(&value).to_owned();
            value = value.strip_suffix('%').unwrap_or(&value).to_owned();
        }
        Some(value)
    })
}

pub(crate) fn group_filter_row(doctype: &str, field: &str, value: &str) -> serde_json::Value {
    let key = group_filter_key(field);
    if key == "_assign" {
        let value = if value.is_empty() { "not set" } else { value };
        return serde_json::json!([doctype, key, "like", format!("%{value}%")]);
    }
    if value.is_empty() || (key == "_user_tags" && value == "No Tags") {
        return serde_json::json!([doctype, key, "is", "not set"]);
    }
    if key == "_user_tags" {
        return serde_json::json!([doctype, key, "like", format!("%{value}%")]);
    }
    serde_json::json!([doctype, key, "=", value])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GroupByOptionData {
    pub(crate) value: String,
    pub(crate) label: String,
    pub(crate) count: String,
    pub(crate) selected: bool,
}

fn group_count_text(count: &serde_json::Value) -> String {
    count.as_i64().map(|count| count.to_string())
        .or_else(|| count.as_f64().map(|count| if count.fract() == 0.0 { format!("{count:.0}") } else { count.to_string() }))
        .unwrap_or_else(|| count.as_str().unwrap_or("0").to_owned())
}

fn group_count_nonzero(count: &serde_json::Value) -> bool {
    count.as_f64().map(|count| count != 0.0)
        .or_else(|| count.as_str().and_then(|count| count.parse::<f64>().ok()).map(|count| count != 0.0))
        .unwrap_or(false)
}

pub(crate) fn load_group_by_options(
    client: &khitmee_erp::ErpClient,
    doctype: &str,
    field_key: &str,
    fieldtype: &str,
    filters: &[serde_json::Value],
    current_user: &str,
) -> Result<Vec<GroupByOptionData>, String> {
    let applied = group_filter_value(filters, field_key);
    if field_key == "tags" {
        let payload = client.sidebar_stats(doctype, filters).map_err(|error| error.to_string())?;
        let rows = payload.get("stats")
            .and_then(|stats| stats.get("_user_tags"))
            .and_then(|rows| rows.as_array())
            .cloned()
            .unwrap_or_default();
        return Ok(rows.iter().filter_map(|row| {
            let pair = row.as_array()?;
            let count = pair.get(1)?;
            if !group_count_nonzero(count) {
                return None;
            }
            let value = pair.first().and_then(|value| value.as_str()).unwrap_or_default().to_owned();
            let selected = if value == "No Tags" {
                applied.as_deref() == Some("")
            } else {
                applied.as_deref() == Some(value.as_str())
            };
            Some(GroupByOptionData {
                selected,
                label: value.clone(),
                value,
                count: group_count_text(count),
            })
        }).collect());
    }

    let payload = client.group_by_count(doctype, filters, field_key).map_err(|error| error.to_string())?;
    let mut rows = payload.as_array().cloned().unwrap_or_default();
    rows.retain(|row| group_count_nonzero(&row["count"]));
    rows.retain(|row| {
        !matches!(row["name"].as_str(), Some("Administrator" | "Guest"))
            && row["name"].as_str() != Some(current_user)
    });
    if let Some(me) = payload.as_array().and_then(|rows| rows.iter().find(|row| {
        row["name"].as_str() == Some(current_user) && group_count_nonzero(&row["count"])
    }).cloned()) {
        rows.insert(0, me);
    }
    let mut options = rows.iter().filter_map(|row| {
        let raw_name = row.get("name")?;
        let value = match raw_name {
            serde_json::Value::Null => String::new(),
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string().trim_matches('"').to_owned(),
        };
        let mut label = if value.is_empty() {
            "Not Set".to_owned()
        } else if value == current_user {
            "Me".to_owned()
        } else if fieldtype == "Check" {
            if value == "0" { "No".into() } else { "Yes".into() }
        } else {
            value.clone()
        };
        if fieldtype == "Link" && !value.is_empty() {
            if let Some(title) = row["title"].as_str().filter(|title| !title.is_empty()) {
                label = title.to_owned();
            }
        }
        Some(GroupByOptionData {
            selected: applied.as_deref() == Some(value.as_str()),
            label,
            value,
            count: group_count_text(&row["count"]),
        })
    }).collect::<Vec<_>>();
    if let Some(selected) = options.iter().position(|option| option.selected) {
        let option = options.remove(selected);
        options.insert(0, option);
    }
    Ok(options)
}

fn apply_frappe_list(
    app: &AppWindow,
    state: &mut PilotState,
    doctype: &str,
    meta: &serde_json::Value,
    boot: Option<&serde_json::Value>,
    list: std::sync::Arc<LoadedList>,
) {
    list.preferences.apply(state, doctype);
    let LoadedList { definition, values, base_filter_count, total_count, list_js, .. } = list.as_ref();
    state.frappe_list_fields = definition.iter().map(|(name, ..)| name.clone()).collect();
    let columns = definition
        .iter()
        .map(|(_, label, numeric, _, width)| FrappeListColumn {
            label: label.clone().into(),
            numeric: *numeric,
            width: *width,
        })
        .collect::<Vec<_>>();
    let active_filter_count = *base_filter_count + state.frappe_filters.values().filter(|value| !value.trim().is_empty()).count();
    app.set_frappe_active_filter_count(active_filter_count as i32);
    let (current_filters, _) = list_query_filters(
        doctype, &meta, list_js,
        state.frappe_list_route_filters.as_ref().or(state.frappe_list_saved_filters.as_ref()),
        &state.frappe_filters,
    );
    app.set_frappe_applied_filters(slint_model(current_filters.iter().filter_map(|row| {
        let field = row[1].as_str()?;
        Some(crate::FrappeNamedField {
            key: field.into(),
            label: format!("{} {} {}", frappe_field_label(&meta, field), frappe_scalar_text(row.get(2), false), frappe_scalar_text(row.get(3), false)).into(),
        })
    }).collect()));
    let mut available = vec![crate::FrappeNamedField { key: "name".into(), label: "ID".into() }];
    available.extend(frappe_fields(&meta).iter().filter_map(|field| {
        let key = field["fieldname"].as_str()?;
        let kind = field["fieldtype"].as_str()?;
        if frappe_boolish(field.get("hidden")) || !super::form::frappe_field_supported(kind)
            || matches!(kind, "Table" | "Table MultiSelect" | "HTML" | "Button" | "Heading" | "Image") {
            return None;
        }
        Some(crate::FrappeNamedField { key: key.into(), label: frappe_field_label(&meta, key).into() })
    }));
    let mut sort_fields = ["creation", "modified", "name"].into_iter()
        .map(|key| crate::FrappeNamedField { key: key.into(), label: frappe_field_label(&meta, key).into() })
        .collect::<Vec<_>>();
    sort_fields.extend(definition.iter().filter(|(key, ..)| !matches!(key.as_str(), "_status" | "creation" | "modified" | "name"))
        .map(|(key, label, ..)| crate::FrappeNamedField { key: key.as_str().into(), label: label.as_str().into() }));
    app.set_frappe_list_filter_choices(slint_model(available.clone()));
    app.set_frappe_list_filter_labels(slint_model(available.into_iter().map(|field| field.label).collect()));
    app.set_frappe_list_sort_fields(slint_model(sort_fields));
    let total_count = total_count.unwrap_or(values.len() as i64);
    let total_text = if total_count > 1000 { "1,000+".to_owned() } else { total_count.to_string() };
    app.set_frappe_count_text(format!("{} of {}", values.len(), total_text).into());
    app.set_frappe_show_load_more(values.len() < total_count as usize);
    let mut filter_x = 296.0;
    let mut filter_y = 62.0;
    let mut filter_bottom: f32 = 84.0;
    let filter_definition = frappe_filter_definition(&meta);
    let filter_fields = filter_definition
        .iter()
        .map(|(key, label, fieldtype)| {
            // oracle-measured standard-filter geometry: fixed 150px-wide controls at
            // pitch 150 starting x296, wrapping when exceeding the filter-section
            // boundary (~861px at 1180 viewport), row pitch 49px, control height 33px.
            if filter_x + 150.0 > 861.0 {
                filter_x = 296.0;
                filter_y += 44.0;
            }
            filter_bottom = filter_bottom.max(filter_y + 28.0);
            let saved_value = current_filters.iter().find(|row| row[1].as_str() == Some(key))
                .filter(|row| row[2].as_str().is_some_and(|op| matches!(op, "=" | "like")))
                .map(|row| {
                    let value = frappe_scalar_text(row.get(3), false);
                    if row[2].as_str() == Some("like") { value.trim_matches('%').to_owned() } else { value }
                })
                .unwrap_or_default();
            let value = state.frappe_filters.get(key).cloned().unwrap_or(saved_value);
            let choices = if fieldtype == "Select" {
                std::iter::once("All").chain(frappe_fields(&meta).iter()
                    .find(|field| field["fieldname"].as_str() == Some(key))
                    .and_then(|field| field["options"].as_str())
                    .unwrap_or_default().lines().map(str::trim).filter(|v| !v.is_empty()))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let selected_index = choices.iter().position(|choice| *choice == value).map_or(-1, |i| i as i32);
            let field = FrappeFilterField {
                key: key.clone().into(),
                label: label.clone().into(),
                x: filter_x,
                y: filter_y,
                width: 150.0,
                checked: fieldtype == "Check" && value == "1",
                value: value.into(),
                selected_index,
                choices: slint_model(choices.into_iter().map(SharedString::from).collect()),
                has_operator: matches!(fieldtype.as_str(), "Data" | "Read Only" | "Small Text" | "Text"),
                operator_icon: frappe_icon_image(state, "frappe", Some("equal-approximately")),
                is_check: fieldtype == "Check",
            };
            filter_x += 150.0;
            field
        })
        .collect::<Vec<_>>();
    let filter_signature = format!(
        "{}:{}",
        doctype,
        filter_fields
            .iter()
            .map(|field| format!("{}:{}:{}:{}:{}", field.key, field.label, field.x, field.value, field.checked))
            .collect::<Vec<_>>()
            .join("|")
    );
    if state.frappe_filter_signature != filter_signature {
        state.frappe_filter_signature = filter_signature;
        app.set_frappe_filter_fields(slint_model(filter_fields));
    }
    let group_fields = state.frappe_list_group_by_fields.get(doctype).map(Vec::as_slice).unwrap_or_default();
    app.set_frappe_group_fields(slint_model(group_by_field_definitions(&meta, group_fields)));
    app.set_frappe_table_top(100.0);
    // oracle architecture: DocField.width declarative metadata pins a column as
    // fixed flex-basis (`cint(col.df.width)` -> `flex: 0 0 <width>px`, clamped
    // 50..400 in apply_column_widths); unpinned columns share the remaining
    // level width equally. The width string is already carried on the column
    // model from the DocType metadata; clamp it the same way here.
    let mut columns = columns;
    for column in columns.iter_mut() {
        if column.width > 0.0 {
            column.width = column.width.clamp(50.0, 400.0);
        }
    }
    app.set_frappe_list_columns(slint_model(columns));
    app.set_frappe_filter_text(state.frappe_filter.clone().into());
    let sort_label = if state.frappe_sort_field.is_empty() {
        meta.get("sort_field")
            .and_then(|value| value.as_str())
            .unwrap_or("creation")
    } else {
        state.frappe_sort_field.as_str()
    };
    app.set_frappe_sort_label(frappe_field_label(&meta, sort_label).into());
    app.set_frappe_sort_ascending(state.frappe_sort_ascending);
    app.set_frappe_page_size(state.frappe_page_size as i32);
    app.set_frappe_list_loading(false);
    app.set_frappe_list_error_message("".into());
    app.set_frappe_list_empty_title(format!("No {doctype} yet").into());
    app.set_frappe_list_empty_description(format!("Create the first {doctype} document to see it here.").into());
    state.desk_loads.list_grid = Some(ListGrid {
        page: list,
        meta: meta.clone(),
        tz_offset: frappe_boot_tz_offset(boot),
        comment_icon: frappe_icon_image(state, "frappe", Some("message-circle")),
        like_icon: frappe_icon_image(state, "frappe", Some("heart")),
        selected: HashSet::new(),
    });
    sync_list_window(app, state);
}




fn project_list_window(grid: &ListGrid, defaults: &crate::SysDefaults, boot: Option<&serde_json::Value>, first: usize, size: usize)
    -> Vec<FrappeListRow>
{
    let LoadedList { definition, list_js, keys, values, link_titles, .. } = grid.page.as_ref();
    let meta = &grid.meta;
    let mut rows = Vec::new();
    let key_positions: HashMap<_, _> = keys.iter().enumerate()
        .filter_map(|(index, key)| Some((key.as_str()?, index))).collect();
    let key_index = |key: &str| key_positions.get(key).copied();
    let types = definition.iter().map(|(fieldname, ..)| {
        frappe_field_type_and_precision(meta, fieldname)
    }).collect::<Vec<_>>();
    let needs_document = !list_js.formatters.is_empty() || types.iter().any(|(kind, _)| kind == "Currency");
    for (row_index, row_values) in values.iter().enumerate().skip(first).take(size) {
        let Some(row_values) = row_values.as_array() else {
            continue;
        };
        let mut row_map = serde_json::Map::new();
        if needs_document {
            for (index, key) in keys.iter().enumerate() {
                if let (Some(key), Some(value)) = (key.as_str(), row_values.get(index)) {
                    row_map.insert(key.to_owned(), value.clone());
                }
            }
        }
        let row_document = serde_json::Value::Object(row_map);
        let name = key_index("name")
            .and_then(|index| row_values.get(index))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let mut title = SharedString::from(name.as_str());
        let mut cells = Vec::with_capacity(definition.len());
        for (column_index, (fieldname, _, numeric, _currency, _width)) in
            definition.iter().enumerate()
        {
            let status_value = key_index("status")
                .and_then(|index| row_values.get(index))
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty());
            let value = if fieldname == "_status" {
                if status_value.is_some() {
                    key_index("status").and_then(|index| row_values.get(index))
                } else {
                    key_index("docstatus").and_then(|index| row_values.get(index))
                }
            } else {
                key_index(fieldname).and_then(|index| row_values.get(index))
            };
            let (cell_fieldtype, precision) = &types[column_index];
            let filter_value = match value {
                Some(serde_json::Value::String(value)) => value.clone(),
                Some(serde_json::Value::Number(value)) => value.to_string(),
                _ => String::new(),
            };
            let filterable = column_index != 0
                && fieldname != "_status"
                && !filter_value.is_empty()
                && !list_js.formatters.contains_key(fieldname);
            let mut cell = FrappeListCell {
                column_index: column_index as i32,
                filter_field: if filterable { fieldname.as_str().into() } else { "".into() },
                filter_value: filter_value.into(),
                text: if fieldname == "_status" {
                    let explicit_status = key_index("status")
                        .and_then(|index| row_values.get(index))
                        .and_then(|value| value.as_str())
                        .filter(|value| !value.trim().is_empty());
                    if let Some(text) = explicit_status {
                        text.into()
                    } else if let Some(disabled) = key_index("disabled")
                        .and_then(|index| row_values.get(index))
                        .and_then(|value| value.as_i64())
                    {
                        if disabled != 0 { "Disabled".into() } else { "Enabled".into() }
                    } else if let Some(enabled) = key_index("enabled")
                        .and_then(|index| row_values.get(index))
                        .and_then(|value| value.as_i64())
                    {
                        if enabled != 0 { "Enabled".into() } else { "Disabled".into() }
                    } else {
                        match key_index("docstatus")
                            .and_then(|index| row_values.get(index))
                            .and_then(|value| value.as_i64())
                            .unwrap_or(0)
                        {
                            1 => "Submitted".into(),
                            2 => "Cancelled".into(),
                            _ => "Draft".into(),
                        }
                    }
                } else {
                    {
                        let currency_code = if cell_fieldtype == "Currency" {
                            frappe_currency_code_for_field(defaults, boot, &row_document, meta, fieldname)
                        } else {
                            String::new()
                        };
                        if let Some(formatter) = list_js.formatters.get(fieldname) {
                            frappe_execute_list_formatter(formatter, value, &row_document)
                                .map(|formatted| frappe_compare_text(Some(&formatted)))
                                .unwrap_or_default()
                                .into()
                        } else if cell_fieldtype == "Check" {
                            "".into()
                        } else if cell_fieldtype == "Link" {
                            let raw = value.and_then(|entry| entry.as_str()).unwrap_or_default();
                            if let Some(title) = link_titles.get(&(fieldname.clone(), raw.to_owned())) {
                                title.clone().into()
                            } else {
                                frappe_list_scalar_text_with_type(value, cell_fieldtype, *precision, &currency_code, defaults).into()
                            }
                        } else {
                            frappe_list_scalar_text_with_type(value, cell_fieldtype, *precision, &currency_code, defaults).into()
                        }
                    }
                },
                numeric: *numeric,
                strong: column_index == 0,
                pill: fieldname == "_status",
                pill_theme: "".into(),
                check: cell_fieldtype == "Check" && !list_js.formatters.contains_key(fieldname),
                checked: cell_fieldtype == "Check" && frappe_boolish(value),
            };
            if cell_fieldtype == "Select" && !cell.text.trim().is_empty() {
                cell.pill = true;
            }
            cell.pill_theme = frappe_list_indicator_theme(cell.text.as_str()).into();
            if column_index == 0 && !cell.text.trim().is_empty() {
                title = cell.text.clone();
            }
            cells.push(cell);
        }
        rows.push(FrappeListRow {
            name: name.clone().into(),
            selected: grid.selected.contains(name.as_str()),
            title,
            cells: slint_model(cells),
            y: row_index as f32 * 41.0,
            status: String::new().into(),
            modified_text: frappe_relative_time_short(key_index("modified").and_then(|index| row_values.get(index)), grid.tz_offset).into(),
            comment_count: key_index("_comment_count")
                .and_then(|index| row_values.get(index))
                .and_then(|value| value.as_i64())
                .unwrap_or(0)
                .to_string()
                .into(),
            comment_icon: grid.comment_icon.clone(),
            like_icon: grid.like_icon.clone(),
        });
    }
    rows
}

#[cfg(test)]
mod list_format_tests {
    use super::*;

    fn meta() -> serde_json::Value {
        serde_json::json!({
            "fields": [
                {"fieldname": "grand_total", "fieldtype": "Currency", "options": "currency", "label": "Grand Total"}
            ]
        })
    }

    #[test]
    fn currency_cell_uses_document_currency_code_and_site_format() {
        let mut defaults = crate::SysDefaults::default();
        defaults.number_format = "#,##,###.##".into();
        defaults.currency_number_format = "#,##,###.##".into();
        let document = serde_json::json!({"currency": "USD"});
        let code = frappe_currency_code_for_field(&defaults, None, &document, &meta(), "grand_total");
        assert_eq!(code, "USD");
        let text = frappe_list_scalar_text_with_type(Some(&serde_json::json!(1234567.5)), "Currency", 2, &code, &defaults);
        assert_eq!(text, "USD 12,34,567.50");
    }

    #[test]
    fn currency_cell_falls_back_to_default_company_currency() {
        let defaults = crate::SysDefaults::default();
        let document = serde_json::json!({});
        let code = frappe_currency_code_for_field(&defaults, None, &document, &meta(), "grand_total");
        assert_eq!(code, "MMK");
        assert_eq!(
            frappe_list_scalar_text_with_type(Some(&serde_json::json!(1234.5)), "Currency", 2, &code, &defaults),
            "MMK 1,234.50"
        );
    }

    #[test]
    fn numeric_and_date_cells_use_site_aware_formatters() {
        let mut defaults = crate::SysDefaults::default();
        defaults.number_format = "#.###,##".into();
        defaults.date_format = "dd-mm-yyyy".into();
        assert_eq!(
            frappe_list_scalar_text_with_type(Some(&serde_json::json!(12345.5)), "Float", 2, "", &defaults),
            "12.345,50"
        );
        assert_eq!(
            frappe_list_scalar_text_with_type(Some(&serde_json::json!("2026-03-28")), "Date", 0, "", &defaults),
            "28-03-2026"
        );
    }

    #[test]
    fn restored_page_size_uses_the_screen_default_not_saved_user_settings() {
        let client = ErpClient::from_session_sid("http://127.0.0.1", "fixture").unwrap();
        let metadata = serde_json::json!({"docs": [{"name": "Sales Invoice", "fields": []}]});
        let meta = serde_json::json!({"name": "Sales Invoice", "fields": []});
        for default in [20, 100] {
            let user_settings = serde_json::json!({
                "List": {"page_length": 100, "sort_by": "modified", "sort_order": "desc"}
            }).as_object().unwrap().clone();
            let preferences = ListPreferences::restore(
                &client,
                Some(user_settings),
                "Sales Invoice",
                &metadata,
                &meta,
                &serde_json::json!({}),
                &FrappeListJsConfig {
                    add_fields: Vec::new(),
                    filters: Vec::new(),
                    formatters: std::collections::HashMap::new(),
                    renames: std::collections::HashMap::new(),
                },
                default,
                false,
            );
            assert_eq!(preferences.page_size, default);
            assert_eq!(preferences.limit, default);
            assert_eq!(preferences.sort_field, "modified");
        }
    }

    #[test]
    fn group_by_preferences_read_root_user_settings_fields() {
        let settings = serde_json::json!({
            "group_by_fields": ["status", "owner", "status"],
            "List": {"group_by_fields": ["not_the_desk_key"]}
        });
        assert_eq!(list_group_by_fields(Some(&settings)), vec![
            "status".to_owned(), "owner".to_owned(),
        ]);
        assert!(list_group_by_fields(Some(&serde_json::json!({"group_by_fields": []}))).is_empty());
    }
}

#[cfg(test)]
#[path = "list_load_tests.rs"]
mod list_load_tests;
