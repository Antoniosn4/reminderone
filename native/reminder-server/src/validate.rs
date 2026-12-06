//! Validação no formato do FastAPI/Pydantic v2: cada erro vira
//! `{"type", "loc", "msg", "input", "ctx"?}` e a resposta é 422
//! `{"detail": [erros]}`. As regras de coerção seguem o modo "lax" do
//! Pydantic (medidas contra o servidor Python):
//! - `bool`: `true/false`, `0/1`, `0.0/1.0` e os textos `0, off, f, false, n,
//!   no, 1, on, t, true, y, yes` (sem diferenciar maiúsculas, sem aparar);
//! - `int` na query: aparar espaços, sinal, `_` entre dígitos e `.0…` no fim;
//! - `float` na query: como o `float()` do Python, com `_` entre dígitos;
//! - `str`: tamanho em caracteres (não em bytes) e padrão com `\d` Unicode.

use regex::Regex;
use serde_json::{json, Map, Value};

pub type Loc = Vec<Value>;

#[derive(Debug, Default)]
pub struct Errors(pub Vec<Value>);

impl Errors {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn push(&mut self, kind: &str, loc: &[Value], msg: impl Into<String>, input: Value, ctx: Option<Value>) {
        let mut error = Map::new();
        error.insert("type".into(), json!(kind));
        error.insert("loc".into(), Value::Array(loc.to_vec()));
        error.insert("msg".into(), json!(msg.into()));
        error.insert("input".into(), input);
        if let Some(ctx) = ctx {
            error.insert("ctx".into(), ctx);
        }
        self.0.push(Value::Object(error));
    }

    pub fn extend(&mut self, other: Errors) {
        self.0.extend(other.0);
    }
}

pub fn loc(parts: &[&str]) -> Loc {
    parts.iter().map(|part| json!(part)).collect()
}

pub fn child(base: &[Value], part: impl Into<Value>) -> Loc {
    let mut path = base.to_vec();
    path.push(part.into());
    path
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        format!("{count} {word}")
    } else {
        format!("{count} {word}s")
    }
}

pub fn missing(errors: &mut Errors, at: &[Value], parent: Value) {
    errors.push("missing", at, "Field required", parent, None);
}

pub fn model_attributes_type(errors: &mut Errors, at: &[Value], input: Value) {
    errors.push(
        "model_attributes_type",
        at,
        "Input should be a valid dictionary or object to extract fields from",
        input,
        None,
    );
}

#[derive(Clone, Copy, Default)]
pub struct StrRule<'a> {
    pub min: Option<usize>,
    pub max: Option<usize>,
    pub pattern: Option<(&'a Regex, &'a str)>,
}

/// Campo de texto de um objeto. `default` = campo opcional.
pub fn str_field(
    errors: &mut Errors,
    object: &Map<String, Value>,
    key: &str,
    at: &[Value],
    rule: StrRule,
    default: Option<&str>,
) -> Option<String> {
    let path = child(at, key);
    let Some(value) = object.get(key) else {
        if let Some(default) = default {
            return Some(default.to_string());
        }
        missing(errors, &path, Value::Object(object.clone()));
        return None;
    };
    check_str(errors, value, &path, rule)
}

pub fn check_str(errors: &mut Errors, value: &Value, path: &[Value], rule: StrRule) -> Option<String> {
    let Some(text) = value.as_str() else {
        errors.push("string_type", path, "Input should be a valid string", value.clone(), None);
        return None;
    };
    let length = text.chars().count();
    if let Some(min) = rule.min {
        if length < min {
            errors.push(
                "string_too_short",
                path,
                format!("String should have at least {}", plural(min, "character")),
                value.clone(),
                Some(json!({"min_length": min})),
            );
            return None;
        }
    }
    if let Some(max) = rule.max {
        if length > max {
            errors.push(
                "string_too_long",
                path,
                format!("String should have at most {}", plural(max, "character")),
                value.clone(),
                Some(json!({"max_length": max})),
            );
            return None;
        }
    }
    if let Some((regex, source)) = rule.pattern {
        if !regex.is_match(text) {
            errors.push(
                "string_pattern_mismatch",
                path,
                format!("String should match pattern '{source}'"),
                value.clone(),
                Some(json!({"pattern": source})),
            );
            return None;
        }
    }
    Some(text.to_string())
}

pub fn bool_field(
    errors: &mut Errors,
    object: &Map<String, Value>,
    key: &str,
    at: &[Value],
    default: Option<bool>,
) -> Option<bool> {
    let path = child(at, key);
    let Some(value) = object.get(key) else {
        if default.is_some() {
            return default;
        }
        missing(errors, &path, Value::Object(object.clone()));
        return None;
    };
    let parsing = |errors: &mut Errors| {
        errors.push(
            "bool_parsing",
            &path,
            "Input should be a valid boolean, unable to interpret input",
            value.clone(),
            None,
        );
        None
    };
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => match text.to_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
            _ => parsing(errors),
        },
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                match integer {
                    0 => Some(false),
                    1 => Some(true),
                    _ => parsing(errors),
                }
            } else if let Some(integer) = number.as_u64() {
                let _ = integer;
                parsing(errors)
            } else {
                let float = number.as_f64().unwrap_or(f64::NAN);
                if float.fract() != 0.0 || !float.is_finite() {
                    errors.push("bool_type", &path, "Input should be a valid boolean", value.clone(), None);
                    None
                } else if float == 0.0 {
                    Some(false)
                } else if float == 1.0 {
                    Some(true)
                } else {
                    parsing(errors)
                }
            }
        }
        _ => {
            errors.push("bool_type", &path, "Input should be a valid boolean", value.clone(), None);
            None
        }
    }
}

/// `Literal[...]` com as opções em ordem.
pub fn literal(errors: &mut Errors, value: &Value, path: &[Value], options: &[&str]) -> Option<String> {
    if let Some(text) = value.as_str() {
        if options.contains(&text) {
            return Some(text.to_string());
        }
    }
    let quoted: Vec<String> = options.iter().map(|option| format!("'{option}'")).collect();
    let expected = match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {}", rest.join(", "), last),
        Some((last, _)) => last.clone(),
        None => String::new(),
    };
    errors.push(
        "literal_error",
        path,
        format!("Input should be {expected}"),
        value.clone(),
        Some(json!({"expected": expected})),
    );
    None
}

/// Inteiro vindo da query, com o valor guardado em i128 (o Python não tem
/// limite; o SQLite tem, e valores grandes demais dão 500 lá na frente).
pub fn parse_py_int(raw: &str) -> Option<i128> {
    let text = raw.trim();
    let text = match text.split_once('.') {
        Some((integer, fraction)) if !fraction.is_empty() && fraction.chars().all(|c| c == '0') => integer,
        Some(_) => return None,
        None => text,
    };
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'+') => (false, &text[1..]),
        Some(b'-') => (true, &text[1..]),
        _ => (false, text),
    };
    let clean = strip_underscores(digits)?;
    if clean.is_empty() || !clean.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let magnitude = clean.parse::<i128>().unwrap_or(i128::MAX);
    Some(if negative { -magnitude } else { magnitude })
}

/// `_` só entre dígitos (`1_0` sim; `_1`, `1_` e `1__0` não).
fn strip_underscores(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'_' {
            let before = index.checked_sub(1).and_then(|i| bytes.get(i)).is_some_and(u8::is_ascii_digit);
            let after = bytes.get(index + 1).is_some_and(u8::is_ascii_digit);
            if !before || !after {
                return None;
            }
        }
    }
    Some(text.replace('_', ""))
}

pub fn parse_py_float(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let clean = strip_underscores(text)?;
    // `f64::from_str` aceita o que o `float()` do Python aceita aqui
    // (sinal, ".5", "5.", expoente, inf/infinity/nan sem diferenciar maiúsculas)
    // e recusa hexadecimal e vírgula.
    clean.parse::<f64>().ok()
}

pub struct IntRule {
    pub ge: Option<i128>,
    pub le: Option<i128>,
}

/// Parâmetro inteiro da query (último valor vence, como no Starlette).
pub fn query_int(errors: &mut Errors, raw: Option<&str>, name: &str, default: i128, rule: IntRule) -> Option<i128> {
    let path = loc(&["query", name]);
    let Some(raw) = raw else { return Some(default) };
    let Some(value) = parse_py_int(raw) else {
        errors.push(
            "int_parsing",
            &path,
            "Input should be a valid integer, unable to parse string as an integer",
            json!(raw),
            None,
        );
        return None;
    };
    if let Some(le) = rule.le {
        if value > le {
            errors.push(
                "less_than_equal",
                &path,
                format!("Input should be less than or equal to {le}"),
                json!(raw),
                Some(json!({"le": le as i64})),
            );
            return None;
        }
    }
    if let Some(ge) = rule.ge {
        if value < ge {
            errors.push(
                "greater_than_equal",
                &path,
                format!("Input should be greater than or equal to {ge}"),
                json!(raw),
                Some(json!({"ge": ge as i64})),
            );
            return None;
        }
    }
    Some(value)
}

fn float_text(value: f64) -> String {
    if value.fract() == 0.0 && value.is_finite() {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// Parâmetro decimal da query. O Pydantic confere `le` antes de `ge`, e `nan`
/// falha nos dois — por isso a comparação negada (`!(nan <= x)` é verdadeiro).
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub fn query_float(errors: &mut Errors, raw: Option<&str>, name: &str, default: f64, ge: f64, le: f64) -> Option<f64> {
    let path = loc(&["query", name]);
    let Some(raw) = raw else { return Some(default) };
    let Some(value) = parse_py_float(raw) else {
        errors.push(
            "float_parsing",
            &path,
            "Input should be a valid number, unable to parse string as a number",
            json!(raw),
            None,
        );
        return None;
    };
    if !(value <= le) {
        errors.push(
            "less_than_equal",
            &path,
            format!("Input should be less than or equal to {}", float_text(le)),
            json!(raw),
            Some(json!({"le": le})),
        );
        return None;
    }
    if !(value >= ge) {
        errors.push(
            "greater_than_equal",
            &path,
            format!("Input should be greater than or equal to {}", float_text(ge)),
            json!(raw),
            Some(json!({"ge": ge})),
        );
        return None;
    }
    Some(value)
}

/// Parâmetro de caminho com padrão (`Path(pattern=...)`).
pub fn path_param(errors: &mut Errors, value: &str, name: &str, regex: &Regex, source: &str) -> Option<String> {
    check_str(
        errors,
        &json!(value),
        &loc(&["path", name]),
        StrRule { pattern: Some((regex, source)), ..Default::default() },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inteiros_como_o_pydantic() {
        for (raw, expected) in [
            ("5", Some(5)),
            (" 5", Some(5)),
            ("5.0", Some(5)),
            ("5.00", Some(5)),
            ("+5", Some(5)),
            (" +5 ", Some(5)),
            ("-1", Some(-1)),
            ("1_0", Some(10)),
            ("1_0.0", Some(10)),
            ("05", Some(5)),
            ("00", Some(0)),
            ("-0.0", Some(0)),
            ("\t5\n", Some(5)),
            ("5\u{a0}", Some(5)),
            ("\u{2003}5", Some(5)),
            ("1e2", None),
            ("abc", None),
            ("5.5", None),
            ("5.", None),
            (".5", None),
            ("0x10", None),
            ("", None),
            ("1__0", None),
            ("_1", None),
            ("1_", None),
            ("+-5", None),
            ("5 0", None),
            ("\u{661}\u{662}", None),
        ] {
            assert_eq!(parse_py_int(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn decimais_como_o_float_do_python() {
        for (raw, ok) in [
            ("0", true),
            ("25", true),
            ("1e1", true),
            ("-0.0", true),
            ("1_0", true),
            (" 5 ", true),
            (".5", true),
            ("5.", true),
            ("+5", true),
            ("5e-1", true),
            ("nan", true),
            ("inf", true),
            ("Infinity", true),
            ("-inf", true),
            ("abc", false),
            ("0x1", false),
            ("1,5", false),
            ("\u{665}", false),
        ] {
            assert_eq!(parse_py_float(raw).is_some(), ok, "{raw:?}");
        }
    }

    #[test]
    fn literal_lista_as_opcoes() {
        let mut errors = Errors::default();
        literal(&mut errors, &json!("x"), &loc(&["body"]), &["a", "b", "c"]);
        assert_eq!(errors.0[0]["msg"], "Input should be 'a', 'b' or 'c'");
    }
}
