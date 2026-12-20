use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::header::CONTENT_TYPE;
use thiserror::Error;

use super::config::HttpTunnelConfig;
use super::protocol::{
    ProtocolError, ProtocolStatement, parse_connect_response, parse_query_response,
};

pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Error)]
pub(crate) enum HttpTunnelError {
    #[error("HTTP tunnel request timed out after {0:?}")]
    Timeout(Duration),
    #[error("HTTP tunnel request failed: {0}")]
    Transport(String),
    #[error("HTTP tunnel authentication failed with status {0}")]
    Authentication(u16),
    #[error("HTTP tunnel endpoint returned status {0}")]
    HttpStatus(u16),
    #[error("HTTP tunnel response exceeds the {limit}-byte limit")]
    ResponseTooLarge { limit: usize },
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
}

pub(crate) struct HttpTunnelClient {
    config: HttpTunnelConfig,
    http: reqwest::Client,
    pub(crate) max_response_bytes: usize,
}

impl HttpTunnelClient {
    pub(crate) fn new(config: HttpTunnelConfig) -> Result<Self, HttpTunnelError> {
        let timeout = config.timeout;
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .redirect_policy(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| HttpTunnelError::Transport(error.to_string()))?;
        Ok(Self {
            config,
            http,
            max_response_bytes: MAX_RESPONSE_BYTES,
        })
    }

    pub(crate) async fn connect(&self) -> Result<(), HttpTunnelError> {
        let body = self.post("C", None).await?;
        parse_connect_response(&body).map_err(Into::into)
    }

    pub(crate) async fn query(&self, sql: &str) -> Result<ProtocolStatement, HttpTunnelError> {
        let body = self.post("Q", Some(sql)).await?;
        parse_query_response(&body).map_err(Into::into)
    }

    async fn post(&self, action: &str, sql: Option<&str>) -> Result<Vec<u8>, HttpTunnelError> {
        let mut request = self
            .http
            .post(self.config.endpoint.clone())
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(self.form_body(action, sql));
        if let Some(username) = self.config.username.as_deref() {
            request = request.basic_auth(username, self.config.password.as_deref());
        }
        let response = request
            .send()
            .await
            .map_err(|error| self.transport_error(error))?;
        let status = response.status();
        if matches!(status.as_u16(), 401 | 403) {
            return Err(HttpTunnelError::Authentication(status.as_u16()));
        }
        if !status.is_success() {
            return Err(HttpTunnelError::HttpStatus(status.as_u16()));
        }
        self.read_body(response).await
    }

    fn form_body(&self, action: &str, sql: Option<&str>) -> String {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("actn", action);
        form.append_pair("dbfile", &self.config.database_path);
        if let Some(sql) = sql {
            form.append_pair("q[]", &BASE64.encode(sql.as_bytes()));
            form.append_pair("encodeBase64", "1");
        }
        form.finish()
    }

    async fn read_body(&self, mut response: reqwest::Response) -> Result<Vec<u8>, HttpTunnelError> {
        if response
            .content_length()
            .is_some_and(|length| length > self.max_response_bytes as u64)
        {
            return Err(self.too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| self.transport_error(error))?
        {
            body.len()
                .checked_add(chunk.len())
                .filter(|length| *length <= self.max_response_bytes)
                .ok_or_else(|| self.too_large())?;
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    fn too_large(&self) -> HttpTunnelError {
        HttpTunnelError::ResponseTooLarge {
            limit: self.max_response_bytes,
        }
    }

    fn transport_error(&self, error: reqwest::Error) -> HttpTunnelError {
        if error.is_timeout() {
            HttpTunnelError::Timeout(self.config.timeout)
        } else {
            HttpTunnelError::Transport(error.to_string())
        }
    }
}
