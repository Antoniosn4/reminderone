//! Respostas e leitura do corpo no formato do FastAPI/Starlette.

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Response, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use serde_json::{json, Value};

/// Teto do corpo lido. O FastAPI não tem limite; aqui ele só evita que um
/// envio absurdo esgote a memória (o maior corpo legítimo é o áudio, ≤ 10 MB).
pub const MAX_BODY_BYTES: usize = 256 * 1024 * 1024;

/// Marca as respostas que, no Python, vinham do `ServerErrorMiddleware`
/// (fora do CORS): o 500 genérico sai sem os headers de CORS.
#[derive(Clone, Copy)]
pub struct OutsideCors;

pub fn json_response(status: u16, value: &Value) -> Response<Body> {
    let body = serde_json::to_vec(value).expect("JSON serializável");
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("resposta válida")
}

/// `HTTPException(status, detail)` → `{"detail": ...}`.
pub fn detail(status: u16, message: &str) -> Response<Body> {
    json_response(status, &json!({ "detail": message }))
}

pub fn with_header(mut response: Response<Body>, name: &'static str, value: &str) -> Response<Body> {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
    response
}

/// `RequestValidationError` → 422 `{"detail": [erros]}`.
pub fn validation(errors: Vec<Value>) -> Response<Body> {
    json_response(422, &json!({ "detail": errors }))
}

pub fn plain(status: u16, text: &'static str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(text))
        .expect("resposta válida")
}

/// Exceção não tratada no Python: 500 em texto, sem CORS.
pub fn internal_error() -> Response<Body> {
    let mut response = plain(500, "Internal Server Error");
    response.extensions_mut().insert(OutsideCors);
    response
}

pub fn html(text: &'static str) -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Body::from(text))
        .expect("resposta válida")
}

/// Os headers do Starlette são decodificados como latin-1.
pub fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|value| value.as_bytes().iter().map(|&byte| byte as char).collect())
}

pub async fn read_body(body: Body) -> Result<Bytes, Response<Body>> {
    let limited = http_body_util::Limited::new(body, MAX_BODY_BYTES);
    match limited.collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(error) => {
            if error.downcast_ref::<http_body_util::LengthLimitError>().is_some() {
                Err(detail(413, "Áudio muito grande: máximo 10 MB."))
            } else {
                Err(detail(400, "There was an error parsing the body"))
            }
        }
    }
}

/// O que o FastAPI entrega para a validação do corpo.
pub enum ParsedBody {
    /// Corpo vazio.
    Empty,
    Json(Value),
    /// Content-type que não é JSON: o Pydantic recebe o texto.
    Raw(String),
}

/// `email.message.Message` do Python: tipo inválido vira `text/plain`.
fn content_type_parts(raw: &str) -> (String, String) {
    let essence = raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match essence.split_once('/') {
        Some((main, sub)) if !main.is_empty() && !sub.is_empty() && !sub.contains('/') => {
            (main.trim().to_string(), sub.trim().to_string())
        }
        _ => ("text".into(), "plain".into()),
    }
}

/// Mesmas regras do `get_request_handler` do FastAPI 0.111: sem content-type
/// ou `application/json`/`application/*+json`, o corpo é JSON; JSON inválido
/// é 422 `json_invalid` antes de qualquer dependência.
pub fn parse_json_body(headers: &HeaderMap, bytes: &Bytes) -> Result<ParsedBody, Response<Body>> {
    if bytes.is_empty() {
        return Ok(ParsedBody::Empty);
    }
    let is_json = match header_text(headers, "content-type") {
        None => true,
        Some(raw) if raw.is_empty() => true,
        Some(raw) => {
            let (main, sub) = content_type_parts(&raw);
            main == "application" && (sub == "json" || sub.ends_with("+json"))
        }
    };
    if !is_json {
        return Ok(ParsedBody::Raw(String::from_utf8_lossy(bytes).into_owned()));
    }
    // `json.loads(bytes)` aceita o BOM do UTF-8.
    let source = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    match serde_json::from_slice::<Value>(source) {
        Ok(value) => Ok(ParsedBody::Json(value)),
        Err(error) => {
            let position = char_offset(source, error.line(), error.column());
            Err(validation(vec![json!({
                "type": "json_invalid",
                "loc": ["body", position],
                "msg": "JSON decode error",
                "input": {},
                "ctx": {"error": json_error_text(&error)},
            })]))
        }
    }
}

fn char_offset(source: &[u8], line: usize, column: usize) -> usize {
    let text = String::from_utf8_lossy(source);
    let mut offset = 0;
    for (index, current) in text.split('\n').enumerate() {
        if index + 1 == line {
            return offset + column.saturating_sub(1).min(current.chars().count());
        }
        offset += current.chars().count() + 1;
    }
    offset
}

fn json_error_text(error: &serde_json::Error) -> String {
    use serde_json::error::Category;
    match error.classify() {
        Category::Eof => "Expecting value".into(),
        _ => {
            let text = error.to_string();
            text.split(" at line ").next().unwrap_or(&text).to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_como_o_email_message() {
        assert_eq!(content_type_parts("application/json; charset=latin-1"), ("application".into(), "json".into()));
        assert_eq!(content_type_parts("Application/VND.api+JSON"), ("application".into(), "vnd.api+json".into()));
        assert_eq!(content_type_parts("lixo"), ("text".into(), "plain".into()));
    }
}
