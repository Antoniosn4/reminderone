//! `/openapi.json`, `/docs`, `/redoc` e `/docs/oauth2-redirect`, iguais aos
//! que o FastAPI gerava. Os arquivos em `assets/` são capturados do servidor
//! Python; o teste de contrato avisa se eles ficarem diferentes.

use axum::body::Body;
use axum::http::{header, Response};

use crate::http::html;

const OPENAPI: &str = include_str!("../assets/openapi.json");
const SWAGGER: &str = include_str!("../assets/docs.html");
const REDOC: &str = include_str!("../assets/redoc.html");
const OAUTH2_REDIRECT: &str = include_str!("../assets/oauth2-redirect.html");

pub fn openapi() -> Response<Body> {
    Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(OPENAPI))
        .expect("resposta válida")
}

pub fn swagger() -> Response<Body> {
    html(SWAGGER)
}

pub fn redoc() -> Response<Body> {
    html(REDOC)
}

pub fn oauth2_redirect() -> Response<Body> {
    html(OAUTH2_REDIRECT)
}
