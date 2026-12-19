//! Supabase 云端 API 客户端实现
//!
//! 使用 Supabase 作为云端后端服务。
//! 支持 401 响应自动刷新 token 和请求重试。

use crate::cloud_sync::client::*;
use crate::cloud_sync::models::*;
use crate::license::SubscriptionInfo;
use crate::llm::ChatStream;
use anyhow::anyhow;
use async_trait::async_trait;
use futures::AsyncReadExt;
use futures_util::StreamExt;
use futures_util::stream;
use gpui::http_client::{AsyncBody, HttpClient, Method, Request, Response, StatusCode};
use llm_connector::{ChatRequest, StreamingResponse};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tracing::{debug, error, info, warn};

/// Supabase 客户端配置
#[derive(Debug, Clone)]
pub struct SupabaseConfig {
    /// 项目 URL（如 https://xxx.supabase.co）
    pub project_url: String,
    /// API Key（anon key）
    pub api_key: String,
}

/// Supabase 认证状态
#[derive(Debug, Clone)]
struct AuthState {
    /// 访问令牌
    access_token: Option<String>,
    /// 刷新令牌
    refresh_token: Option<String>,
    /// 用户 ID
    user_id: Option<String>,
    /// 令牌过期时间（Unix 时间戳）
    expires_at: i64,
}

/// 会话过期事件回调类型
pub type SessionExpiredCallback = Arc<dyn Fn() + Send + Sync>;
/// 自动刷新成功回调类型
pub type TokenRefreshedCallback = Arc<dyn Fn(AuthResponse) + Send + Sync>;

/// Token 刷新状态
struct RefreshState {
    /// 是否正在刷新
    refreshing: AtomicBool,
    /// 刷新锁（确保同时只有一个刷新操作）
    refresh_lock: AsyncMutex<()>,
    /// 刷新完成通知
    refresh_notify: Notify,
    /// 最近一次刷新结果（用于并发等待方复用）
    last_refresh_result: RwLock<Option<Result<AuthResponse, CloudApiError>>>,
}

impl Default for RefreshState {
    fn default() -> Self {
        Self {
            refreshing: AtomicBool::new(false),
            refresh_lock: AsyncMutex::new(()),
            refresh_notify: Notify::new(),
            last_refresh_result: RwLock::new(None),
        }
    }
}

/// Supabase 客户端
pub struct SupabaseClient {
    config: SupabaseConfig,
    http: Arc<dyn HttpClient>,
    auth_state: RwLock<AuthState>,
    refresh_state: RefreshState,
    /// 会话过期回调
    on_session_expired: RwLock<Option<SessionExpiredCallback>>,
    /// 自动刷新成功回调（用于持久化最新 token）
    on_token_refreshed: RwLock<Option<TokenRefreshedCallback>>,
}

impl SupabaseClient {
    /// 创建新的 Supabase 客户端
    pub fn new(config: SupabaseConfig, http: Arc<dyn HttpClient>) -> Self {
        Self {
            config,
            http,
            auth_state: RwLock::new(AuthState {
                access_token: None,
                refresh_token: None,
                user_id: None,
                expires_at: 0,
            }),
            refresh_state: RefreshState::default(),
            on_session_expired: RwLock::new(None),
            on_token_refreshed: RwLock::new(None),
        }
    }

    /// 设置会话过期回调
    pub fn set_session_expired_callback(&self, callback: SessionExpiredCallback) {
        if let Ok(mut cb) = self.on_session_expired.write() {
            *cb = Some(callback);
        }
    }

    /// 设置自动刷新成功回调
    pub fn set_token_refreshed_callback(&self, callback: TokenRefreshedCallback) {
        if let Ok(mut cb) = self.on_token_refreshed.write() {
            *cb = Some(callback);
        }
    }

    /// 触发会话过期回调
    fn notify_session_expired(&self) {
        warn!("[supabase] notifying session expired to UI layer");
        if let Ok(cb) = self.on_session_expired.read() {
            if let Some(callback) = cb.as_ref() {
                callback();
            } else {
                warn!("[supabase] no session expired callback registered");
            }
        }
    }

    /// 触发自动刷新成功回调
    fn notify_token_refreshed(&self, auth: &AuthResponse) {
        if let Ok(cb) = self.on_token_refreshed.read() {
            if let Some(callback) = cb.as_ref() {
                callback(auth.clone());
            }
        }
    }

    /// 设置认证令牌（用于恢复会话）
    pub fn set_auth(&self, access_token: String, refresh_token: String, user_id: String) {
        self.set_auth_with_expiry(access_token, refresh_token, user_id, 0);
    }

    /// 设置认证令牌（包含过期时间）
    pub fn set_auth_with_expiry(
        &self,
        access_token: String,
        refresh_token: String,
        user_id: String,
        expires_at: i64,
    ) {
        if let Ok(mut state) = self.auth_state.write() {
            let token_prefix = if access_token.len() > 20 {
                &access_token[..20]
            } else {
                &access_token
            };
            info!(
                "[supabase] set_auth: user_id={} expires_at={} token_prefix={}...",
                user_id, expires_at, token_prefix
            );
            state.access_token = Some(access_token);
            state.refresh_token = Some(refresh_token);
            state.user_id = Some(user_id);
            state.expires_at = expires_at;
        } else {
            error!("[supabase] set_auth failed: could not acquire auth_state write lock");
        }
    }

    /// 清除认证状态
    pub fn clear_auth(&self) {
        warn!("[supabase] clear_auth called, clearing all auth state");
        if let Ok(mut state) = self.auth_state.write() {
            let user_id = state.user_id.clone().unwrap_or_default();
            info!("[supabase] clearing auth for user_id={}", user_id);
            state.access_token = None;
            state.refresh_token = None;
            state.user_id = None;
            state.expires_at = 0;
        }
    }

    /// 获取当前访问令牌
    fn get_access_token(&self) -> Option<String> {
        self.auth_state
            .read()
            .ok()
            .and_then(|state| state.access_token.clone())
    }

    pub fn access_token_for_rebuild(&self) -> Option<String> {
        self.get_access_token()
    }

    /// 获取当前刷新令牌
    fn get_refresh_token(&self) -> Option<String> {
        self.auth_state
            .read()
            .ok()
            .and_then(|state| state.refresh_token.clone())
    }

    pub fn refresh_token_for_rebuild(&self) -> Option<String> {
        self.get_refresh_token()
    }

    /// 获取当前用户 ID
    fn get_user_id(&self) -> Option<String> {
        self.auth_state
            .read()
            .ok()
            .and_then(|state| state.user_id.clone())
    }

    pub fn user_id_for_rebuild(&self) -> Option<String> {
        self.get_user_id()
    }

    pub fn expires_at_for_rebuild(&self) -> Option<i64> {
        self.auth_state.read().ok().map(|state| state.expires_at)
    }

    /// 构建 Auth API URL
    fn auth_url(&self, path: &str) -> String {
        format!("{}/auth/v1{}", self.config.project_url, path)
    }

    /// 构建 REST API URL
    fn rest_url(&self, table: &str) -> String {
        format!("{}/rest/v1/{}", self.config.project_url, table)
    }

    fn functions_url(&self, function: &str) -> String {
        format!("{}/functions/v1/{}", self.config.project_url, function)
    }

    /// 获取通用请求头
    fn common_headers(&self) -> Vec<(&'static str, String)> {
        vec![
            ("apikey", self.config.api_key.clone()),
            ("Content-Type", "application/json".to_string()),
        ]
    }

    /// 获取认证请求头
    fn auth_headers(&self) -> Result<Vec<(&'static str, String)>, CloudApiError> {
        let token = self.get_access_token().ok_or_else(|| {
            warn!("[supabase] auth_headers: no access token available");
            CloudApiError::NotAuthenticated
        })?;

        let mut headers = self.common_headers();
        headers.push(("Authorization", format!("Bearer {}", token)));
        Ok(headers)
    }

    /// 构建 HTTP 请求
    fn build_request(
        &self,
        method: Method,
        url: &str,
        headers: Vec<(&'static str, String)>,
        body: Option<Vec<u8>>,
    ) -> Result<Request<AsyncBody>, CloudApiError> {
        let mut builder = Request::builder().method(method).uri(url);

        for (key, value) in headers {
            builder = builder.header(key, value);
        }

        let body = body.map(AsyncBody::from).unwrap_or_else(AsyncBody::empty);

        builder
            .body(body)
            .map_err(|e| CloudApiError::NetworkError(e.to_string()))
    }

    /// 发送请求并读取响应体
    async fn send_request(
        &self,
        request: Request<AsyncBody>,
    ) -> Result<(StatusCode, Vec<u8>), CloudApiError> {
        let method = request.method().clone();
        let uri = request.uri().to_string();
        let start = Instant::now();

        debug!("[supabase] request start: {} {}", method, uri);

        let response = self.http.send(request).await.map_err(|e| {
            error!("[supabase] request failed: {} {} - {}", method, uri, e);
            CloudApiError::NetworkError(e.to_string())
        })?;

        let status = response.status();
        let mut body = response.into_body();
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes).await.map_err(|e| {
            error!(
                "[supabase] response read failed: {} {} (status {}) - {}",
                method, uri, status, e
            );
            CloudApiError::NetworkError(e.to_string())
        })?;

        debug!(
            "[supabase] request done: {} {} -> {} ({} ms)",
            method,
            uri,
            status,
            start.elapsed().as_millis()
        );

        Ok((status, bytes))
    }

    // ========================================================================
    // Token 刷新拦截器
    // ========================================================================

    /// 内部刷新 token（不通过拦截器，直接调用 API）
    async fn refresh_token_internal(&self) -> Result<AuthResponse, CloudApiError> {
        let refresh_token = self
            .get_refresh_token()
            .ok_or(CloudApiError::NotAuthenticated)?;
        self.refresh_token_internal_with(&refresh_token).await
    }

    /// 使用指定 refresh token 执行刷新（不通过拦截器，直接调用 API）
    async fn refresh_token_internal_with(
        &self,
        refresh_token: &str,
    ) -> Result<AuthResponse, CloudApiError> {
        #[derive(Serialize)]
        struct RefreshRequest<'a> {
            refresh_token: &'a str,
        }

        let url = self.auth_url("/token?grant_type=refresh_token");
        debug!("[supabase] refresh token: POST {}", url);
        let body = RefreshRequest { refresh_token };
        let headers = self.common_headers();

        let (status, result) = self
            .post_json::<SupabaseAuthResponse, _>(&url, headers, &body)
            .await?;

        if status.is_success() {
            let auth = result.map_err(|e| CloudApiError::ParseError(e))?;

            // 更新本地认证状态
            let expires_at = auth.expires_at.unwrap_or_else(|| {
                auth.expires_in
                    .map(|e| chrono::Utc::now().timestamp() + e)
                    .unwrap_or(0)
            });

            self.set_auth_with_expiry(
                auth.access_token.clone(),
                auth.refresh_token.clone(),
                auth.user.id.clone(),
                expires_at,
            );

            info!(
                "[supabase] refresh token success: user_id={} expires_at={} expires_in={:?}",
                auth.user.id, expires_at, auth.expires_in
            );
            let auth_response = AuthResponse {
                user_id: auth.user.id,
                email: auth.user.email.unwrap_or_default(),
                access_token: auth.access_token,
                refresh_token: auth.refresh_token,
                expires_at,
            };
            self.notify_token_refreshed(&auth_response);
            Ok(auth_response)
        } else {
            let error_body = match &result {
                Ok(_) => "parsed ok but status failed".to_string(),
                Err(e) => e.clone(),
            };
            error!(
                "[supabase] refresh token failed: status={} body={}",
                status, error_body
            );
            Err(CloudApiError::AuthenticationFailed(
                "令牌刷新失败".to_string(),
            ))
        }
    }

    /// 读取最近一次刷新结果（用于并发刷新时复用首个结果）
    fn last_refresh_result(&self) -> Result<AuthResponse, CloudApiError> {
        self.refresh_state
            .last_refresh_result
            .read()
            .ok()
            .and_then(|r| r.clone())
            .unwrap_or_else(|| {
                Err(CloudApiError::AuthenticationFailed(
                    "令牌刷新状态未知".into(),
                ))
            })
    }

    /// 刷新 token（单飞）：同一时刻只执行一次真实刷新，其它请求等待并复用结果
    async fn refresh_token_singleflight(
        &self,
        refresh_token_override: Option<String>,
    ) -> Result<AuthResponse, CloudApiError> {
        // 若已有刷新进行中，等待后直接复用结果
        if self.refresh_state.refreshing.load(Ordering::SeqCst) {
            debug!("[supabase] token refresh in progress, waiting (singleflight)");
            self.refresh_state.refresh_notify.notified().await;
            return self.last_refresh_result();
        }

        // 获取刷新锁，确保同一时刻只有一个真实刷新请求
        let _lock = self.refresh_state.refresh_lock.lock().await;

        // 双重检查，避免等待锁期间被其它协程抢先刷新
        if self.refresh_state.refreshing.load(Ordering::SeqCst) {
            drop(_lock);
            debug!("[supabase] token refresh in progress after lock, waiting (singleflight)");
            self.refresh_state.refresh_notify.notified().await;
            return self.last_refresh_result();
        }

        // 标记开始刷新并清空上一次结果
        self.refresh_state.refreshing.store(true, Ordering::SeqCst);
        if let Ok(mut result) = self.refresh_state.last_refresh_result.write() {
            *result = None;
        }
        info!("[supabase] token refresh starting (singleflight)");

        // 仅由拿到锁的协程发起真实刷新
        let result = match refresh_token_override {
            Some(refresh_token) => self.refresh_token_internal_with(&refresh_token).await,
            None => self.refresh_token_internal().await,
        };

        // 结束刷新并保存结果，唤醒等待者
        self.refresh_state.refreshing.store(false, Ordering::SeqCst);
        if let Ok(mut last_result) = self.refresh_state.last_refresh_result.write() {
            *last_result = Some(result.clone());
        }
        self.refresh_state.refresh_notify.notify_waiters();

        match result {
            Ok(auth_resp) => {
                info!(
                    "[supabase] token refresh succeeded (singleflight): user_id={} new_expires_at={}",
                    auth_resp.user_id, auth_resp.expires_at
                );
                Ok(auth_resp)
            }
            Err(e) => {
                // 仅当认证真正失败时才清除状态并通知会话过期，
                // 网络错误等临时性问题不应视为会话过期
                if e.is_auth_error() {
                    error!(
                        "[supabase] token refresh auth failed (singleflight), clearing auth: {}",
                        e
                    );
                    self.clear_auth();
                    self.notify_session_expired();
                } else {
                    warn!(
                        "[supabase] token refresh failed (singleflight) due to non-auth error, keeping auth state: {}",
                        e
                    );
                }
                Err(e)
            }
        }
    }

    /// 检查 token 是否即将过期（提前 60 秒刷新）
    fn is_token_expiring_soon(&self) -> bool {
        if let Ok(state) = self.auth_state.read() {
            if state.expires_at == 0 {
                // expires_at 为 0 表示未设置，不做主动刷新
                return false;
            }
            let now = chrono::Utc::now().timestamp();
            let expiring = state.expires_at <= now + 60;
            if expiring {
                warn!(
                    "[supabase] token expiring soon: now={} expires_at={} ({}s remaining)",
                    now,
                    state.expires_at,
                    state.expires_at - now
                );
            }
            expiring
        } else {
            false
        }
    }

    /// 确保 token 有效，必要时刷新
    ///
    /// 如果正在刷新，等待刷新完成；否则执行刷新。
    /// 使用锁确保同时只有一个刷新操作。
    async fn ensure_token_valid(&self) -> Result<(), CloudApiError> {
        self.refresh_token_singleflight(None).await.map(|_| ())
    }

    /// 发送 POST 请求并返回 JSON 响应
    async fn post_json<T: serde::de::DeserializeOwned, B: serde::Serialize>(
        &self,
        url: &str,
        headers: Vec<(&'static str, String)>,
        body: &B,
    ) -> Result<(StatusCode, Result<T, String>), CloudApiError> {
        let body_bytes =
            serde_json::to_vec(body).map_err(|e| CloudApiError::ParseError(e.to_string()))?;

        let request = self.build_request(Method::POST, url, headers, Some(body_bytes))?;
        let (status, response_bytes) = self.send_request(request).await?;

        let result = serde_json::from_slice(&response_bytes)
            .map_err(|_| String::from_utf8_lossy(&response_bytes).to_string());

        Ok((status, result))
    }

    /// 发送 GET 请求并返回 JSON 响应
    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        headers: Vec<(&'static str, String)>,
    ) -> Result<(StatusCode, Result<T, String>), CloudApiError> {
        let request = self.build_request(Method::GET, url, headers, None)?;
        let (status, response_bytes) = self.send_request(request).await?;

        let result = serde_json::from_slice(&response_bytes)
            .map_err(|_| String::from_utf8_lossy(&response_bytes).to_string());

        Ok((status, result))
    }

    /// 发送 PATCH 请求并返回 JSON 响应
    async fn patch_json<T: serde::de::DeserializeOwned, B: serde::Serialize>(
        &self,
        url: &str,
        headers: Vec<(&'static str, String)>,
        body: &B,
    ) -> Result<(StatusCode, Result<T, String>), CloudApiError> {
        let body_bytes =
            serde_json::to_vec(body).map_err(|e| CloudApiError::ParseError(e.to_string()))?;

        let request = self.build_request(Method::PATCH, url, headers, Some(body_bytes))?;
        let (status, response_bytes) = self.send_request(request).await?;

        let result = serde_json::from_slice(&response_bytes)
            .map_err(|_| String::from_utf8_lossy(&response_bytes).to_string());

        Ok((status, result))
    }

    /// 发送 DELETE 请求
    async fn delete_request(
        &self,
        url: &str,
        headers: Vec<(&'static str, String)>,
    ) -> Result<(StatusCode, String), CloudApiError> {
        let request = self.build_request(Method::DELETE, url, headers, None)?;
        let (status, body) = self.send_request(request).await?;
        Ok((status, String::from_utf8_lossy(&body).to_string()))
    }

    // ========================================================================
    // 带 401 自动重试的请求方法
    // ========================================================================

    /// 发送带 401 自动重试的 GET 请求
    async fn get_json_with_retry<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<(StatusCode, Result<T, String>), CloudApiError> {
        // 主动检查 token 是否即将过期
        if self.is_token_expiring_soon() {
            info!("[supabase] proactive token refresh before GET {}", url);
            self.ensure_token_valid().await?;
        }

        let headers = self.auth_headers()?;
        let (status, result) = self.get_json::<T>(url, headers).await?;

        if status == StatusCode::UNAUTHORIZED {
            warn!("[supabase] 401 received, refreshing token: GET {}", url);
            // 尝试刷新 token
            self.ensure_token_valid().await?;
            // 重试请求
            let retry_headers = self.auth_headers()?;
            self.get_json::<T>(url, retry_headers).await
        } else {
            Ok((status, result))
        }
    }

    /// 发送带 401 自动重试的 POST 请求
    async fn post_json_with_retry<T: serde::de::DeserializeOwned, B: serde::Serialize>(
        &self,
        url: &str,
        extra_headers: Vec<(&'static str, String)>,
        body: &B,
    ) -> Result<(StatusCode, Result<T, String>), CloudApiError> {
        // 主动检查 token 是否即将过期
        if self.is_token_expiring_soon() {
            info!("[supabase] proactive token refresh before POST {}", url);
            self.ensure_token_valid().await?;
        }

        let mut headers = self.auth_headers()?;
        headers.extend(extra_headers.clone());
        let (status, result) = self.post_json::<T, B>(url, headers, body).await?;

        if status == StatusCode::UNAUTHORIZED {
            warn!("[supabase] 401 received, refreshing token: POST {}", url);
            // 尝试刷新 token
            self.ensure_token_valid().await?;
            // 重试请求
            let mut retry_headers = self.auth_headers()?;
            retry_headers.extend(extra_headers);
            self.post_json::<T, B>(url, retry_headers, body).await
        } else {
            Ok((status, result))
        }
    }

    /// 发送带 401 自动重试的 POST 请求，返回原始响应文本
    ///
    /// RPC 的返回值可能是标量、表或空（`returns void`），失败时又要按服务端
    /// 原文映射提示文案，所以这里不提前反序列化。
    async fn post_raw_with_retry<B: serde::Serialize>(
        &self,
        url: &str,
        extra_headers: Vec<(&'static str, String)>,
        body: &B,
    ) -> Result<(StatusCode, String), CloudApiError> {
        // 主动检查 token 是否即将过期
        if self.is_token_expiring_soon() {
            info!("[supabase] proactive token refresh before POST {}", url);
            self.ensure_token_valid().await?;
        }

        let mut headers = self.auth_headers()?;
        headers.extend(extra_headers.clone());
        let (status, response_body) = self.post_raw(url, headers, body).await?;

        if status == StatusCode::UNAUTHORIZED {
            warn!("[supabase] 401 received, refreshing token: POST {}", url);
            self.ensure_token_valid().await?;
            let mut retry_headers = self.auth_headers()?;
            retry_headers.extend(extra_headers);
            self.post_raw(url, retry_headers, body).await
        } else {
            Ok((status, response_body))
        }
    }

    /// 发送 POST 请求并返回原始响应文本
    async fn post_raw<B: serde::Serialize>(
        &self,
        url: &str,
        headers: Vec<(&'static str, String)>,
        body: &B,
    ) -> Result<(StatusCode, String), CloudApiError> {
        let body_bytes =
            serde_json::to_vec(body).map_err(|e| CloudApiError::ParseError(e.to_string()))?;

        let request = self.build_request(Method::POST, url, headers, Some(body_bytes))?;
        let (status, response_bytes) = self.send_request(request).await?;

        Ok((status, String::from_utf8_lossy(&response_bytes).to_string()))
    }

    /// 发送流式 POST 请求（带 401 自动重试）
    async fn post_stream_with_retry<B: serde::Serialize>(
        &self,
        url: &str,
        body: &B,
    ) -> Result<Response<AsyncBody>, CloudApiError> {
        // 确保 token 有效
        if self.is_token_expiring_soon() {
            info!("[supabase] proactive token refresh before PATCH {}", url);
            self.ensure_token_valid().await?;
        }

        let body_bytes =
            serde_json::to_vec(body).map_err(|e| CloudApiError::ParseError(e.to_string()))?;

        let mut headers = self.auth_headers()?;
        let mut builder = Request::builder().method(Method::POST).uri(url);
        for (key, value) in &headers {
            builder = builder.header(*key, value);
        }
        builder = builder.header("Accept", "text/event-stream");

        let request = builder
            .body(AsyncBody::from(body_bytes.clone()))
            .map_err(|e| CloudApiError::NetworkError(e.to_string()))?;

        let response = self
            .http
            .send(request)
            .await
            .map_err(|e| CloudApiError::NetworkError(format!("请求失败: {}", e)))?;

        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            warn!(
                "[supabase] 401 received, refreshing token: POST (stream) {}",
                url
            );
            self.ensure_token_valid().await?;
            headers = self.auth_headers()?;
            let mut retry_builder = Request::builder().method(Method::POST).uri(url);
            for (key, value) in &headers {
                retry_builder = retry_builder.header(*key, value);
            }
            retry_builder = retry_builder.header("Accept", "text/event-stream");

            let retry_request = retry_builder
                .body(AsyncBody::from(body_bytes))
                .map_err(|e| CloudApiError::NetworkError(e.to_string()))?;

            let retry_response = self
                .http
                .send(retry_request)
                .await
                .map_err(|e| CloudApiError::NetworkError(format!("请求失败: {}", e)))?;

            let retry_status = retry_response.status();
            if retry_status.is_success() {
                return Ok(retry_response);
            }

            let mut retry_body = retry_response.into_body();
            let mut retry_bytes = Vec::new();
            retry_body
                .read_to_end(&mut retry_bytes)
                .await
                .map_err(|e| CloudApiError::NetworkError(format!("读取错误响应失败: {}", e)))?;
            let retry_error_text = String::from_utf8_lossy(&retry_bytes);
            return Err(CloudApiError::AuthenticationFailed(format!(
                "API 请求失败 ({}): {}",
                retry_status, retry_error_text
            )));
        }

        if !status.is_success() {
            let mut body = response.into_body();
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes)
                .await
                .map_err(|e| CloudApiError::NetworkError(format!("读取错误响应失败: {}", e)))?;
            let error_text = String::from_utf8_lossy(&bytes);
            return Err(CloudApiError::ServerError(format!(
                "API 请求失败 ({}): {}",
                status, error_text
            )));
        }

        Ok(response)
    }
    /// 发送带 401 自动重试的 PATCH 请求
    async fn patch_json_with_retry<T: serde::de::DeserializeOwned, B: serde::Serialize>(
        &self,
        url: &str,
        extra_headers: Vec<(&'static str, String)>,
        body: &B,
    ) -> Result<(StatusCode, Result<T, String>), CloudApiError> {
        // 主动检查 token 是否即将过期
        if self.is_token_expiring_soon() {
            info!("[supabase] proactive token refresh before PATCH {}", url);
            self.ensure_token_valid().await?;
        }

        let mut headers = self.auth_headers()?;
        headers.extend(extra_headers.clone());
        let (status, result) = self.patch_json::<T, B>(url, headers, body).await?;

        if status == StatusCode::UNAUTHORIZED {
            warn!("[supabase] 401 received, refreshing token: PATCH {}", url);
            // 尝试刷新 token
            self.ensure_token_valid().await?;
            // 重试请求
            let mut retry_headers = self.auth_headers()?;
            retry_headers.extend(extra_headers);
            self.patch_json::<T, B>(url, retry_headers, body).await
        } else {
            Ok((status, result))
        }
    }

    /// 发送带 401 自动重试的 DELETE 请求
    async fn delete_with_retry(
        &self,
        url: &str,
        extra_headers: Vec<(&'static str, String)>,
    ) -> Result<(StatusCode, String), CloudApiError> {
        // 主动检查 token 是否即将过期
        if self.is_token_expiring_soon() {
            info!("[supabase] proactive token refresh before DELETE {}", url);
            self.ensure_token_valid().await?;
        }

        let mut headers = self.auth_headers()?;
        headers.extend(extra_headers.clone());
        let (status, body) = self.delete_request(url, headers).await?;

        if status == StatusCode::UNAUTHORIZED {
            warn!("[supabase] 401 received, refreshing token: DELETE {}", url);
            // 尝试刷新 token
            self.ensure_token_valid().await?;
            // 重试请求
            let mut retry_headers = self.auth_headers()?;
            retry_headers.extend(extra_headers);
            self.delete_request(url, retry_headers).await
        } else {
            Ok((status, body))
        }
    }

    /// URL 编码
    fn url_encode(s: &str) -> String {
        let mut result = String::new();
        for c in s.chars() {
            match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' | '~' => result.push(c),
                _ => {
                    for b in c.to_string().as_bytes() {
                        result.push_str(&format!("%{:02X}", b));
                    }
                }
            }
        }
        result
    }

    fn format_error_summary<T>(result: &Result<T, String>) -> String {
        match result {
            Ok(_) => "响应解析成功但状态非成功".to_string(),
            Err(body) => Self::truncate_error_body(body),
        }
    }

    fn truncate_error_body(body: &str) -> String {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return "错误响应为空".to_string();
        }

        let max_chars = 800;
        let total = trimmed.chars().count();
        if total > max_chars {
            let truncated: String = trimmed.chars().take(max_chars).collect();
            return format!("{}...(已截断，总长度 {} 字符)", truncated, total);
        }

        trimmed.to_string()
    }
}

// ============================================================================
// Supabase Auth API 响应结构
// ============================================================================

#[derive(Debug, Deserialize)]
struct SupabaseAuthResponse {
    access_token: String,
    refresh_token: String,
    expires_at: Option<i64>,
    expires_in: Option<i64>,
    user: SupabaseUser,
}

/// 注册响应（邮箱确认开启时 token 可能为空）
#[derive(Debug, Deserialize)]
struct SupabaseSignUpResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_at: Option<i64>,
    expires_in: Option<i64>,
    user: SupabaseUser,
}

#[derive(Debug, Deserialize)]
struct SupabaseUser {
    id: String,
    email: Option<String>,
    user_metadata: Option<serde_json::Value>,
    created_at: Option<String>,
}

fn user_info_from_supabase_user(user: SupabaseUser) -> UserInfo {
    let created_at = user
        .created_at
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
        .map(|value| value.timestamp())
        .unwrap_or(0);
    let metadata = user.user_metadata.as_ref();

    UserInfo {
        id: user.id,
        email: user.email.unwrap_or_default(),
        display_name: metadata_string(metadata, "display_name"),
        username: metadata_string(metadata, "username"),
        avatar_url: metadata_string(metadata, "avatar_url"),
        created_at,
    }
}

fn metadata_string(metadata: Option<&serde_json::Value>, key: &str) -> Option<String> {
    metadata
        .and_then(|value| value.get(key))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Deserialize)]
struct SupabaseError {
    error: Option<String>,
    error_description: Option<String>,
    message: Option<String>,
}

// ============================================================================
// 数据库表结构
// ============================================================================

/// 用户配置表记录
#[derive(Debug, Serialize, Deserialize)]
struct UserConfigRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<i64>,
    user_id: String,
    key_verification: String,
    key_version: i32,
    updated_at: Option<String>,
}

/// 用户订阅表记录
#[derive(Debug, Serialize, Deserialize)]
struct SubscriptionRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    user_id: String,
    plan: String,
    status: String,
    expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
}

impl From<SubscriptionRow> for SubscriptionInfo {
    fn from(row: SubscriptionRow) -> Self {
        SubscriptionInfo {
            plan: row.plan,
            status: row.status,
            expires_at: row
                .expires_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|dt| dt.timestamp()),
        }
    }
}

/// 模型列表记录
#[derive(Debug, Serialize, Deserialize)]
struct ModelListRow {
    model: String,
    #[serde(default)]
    enabled: Option<bool>,
}

impl From<ModelListRow> for String {
    fn from(row: ModelListRow) -> Self {
        row.model
    }
}

// ============================================================================
// 统一同步数据行映射（新版 sync_data 表）
// ============================================================================

/// sync_data 表记录
#[derive(Debug, Serialize, Deserialize)]
struct SyncDataRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    owner_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    team_id: Option<String>,
    data_type: String,
    encrypted_data: String,
    #[serde(default = "default_key_version")]
    key_version: i32,
    #[serde(default)]
    checksum: String,
    #[serde(default = "default_row_version")]
    version: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<String>,
}

#[derive(Debug, Serialize)]
struct SyncDataUpdatePayload {
    encrypted_data: String,
    key_version: i32,
    checksum: String,
    team_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<String>,
}

impl From<&CloudSyncData> for SyncDataUpdatePayload {
    fn from(data: &CloudSyncData) -> Self {
        Self {
            encrypted_data: data.encrypted_data.clone(),
            key_version: data.key_version as i32,
            checksum: data.checksum.clone(),
            team_id: data.team_id.clone(),
            deleted_at: data.deleted_at.and_then(|timestamp| {
                chrono::DateTime::from_timestamp_millis(timestamp).map(|value| value.to_rfc3339())
            }),
        }
    }
}

fn validate_sync_data_update(
    requested: &CloudSyncData,
    row: SyncDataRow,
) -> Result<CloudSyncData, CloudApiError> {
    let updated = CloudSyncData::from(row);
    if updated.team_id != requested.team_id {
        return Err(CloudApiError::Conflict(
            "云端团队归属更新未生效，请刷新后重试".to_string(),
        ));
    }
    Ok(updated)
}

fn default_key_version() -> i32 {
    1
}
fn default_row_version() -> i32 {
    1
}

impl From<SyncDataRow> for CloudSyncData {
    fn from(row: SyncDataRow) -> Self {
        CloudSyncData {
            id: row.id.unwrap_or_default(),
            owner_id: row.owner_id,
            team_id: row.team_id,
            data_type: row.data_type,
            encrypted_data: row.encrypted_data,
            key_version: row.key_version as u32,
            checksum: row.checksum,
            version: row.version as u32,
            updated_at: row
                .updated_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0),
            deleted_at: row
                .deleted_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|dt| dt.timestamp_millis()),
        }
    }
}

impl From<&CloudSyncData> for SyncDataRow {
    fn from(data: &CloudSyncData) -> Self {
        SyncDataRow {
            id: if data.id.is_empty() {
                None
            } else {
                Some(data.id.clone())
            },
            owner_id: data.owner_id.clone(),
            team_id: data.team_id.clone(),
            data_type: data.data_type.clone(),
            encrypted_data: data.encrypted_data.clone(),
            key_version: data.key_version as i32,
            checksum: data.checksum.clone(),
            version: data.version as i32,
            updated_at: None,
            created_at: None,
            deleted_at: data.deleted_at.and_then(|ts| {
                chrono::DateTime::from_timestamp_millis(ts).map(|dt| dt.to_rfc3339())
            }),
        }
    }
}

/// teams 表记录
#[derive(Debug, Serialize, Deserialize)]
struct TeamRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    owner_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_verification: Option<String>,
    #[serde(default)]
    key_version: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
}

impl From<TeamRow> for Team {
    fn from(row: TeamRow) -> Self {
        Team {
            id: row.id.unwrap_or_default(),
            name: row.name,
            owner_id: row.owner_id,
            description: row.description,
            key_verification: row.key_verification,
            key_version: row.key_version as u32,
            created_at: row
                .created_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0),
            updated_at: row
                .updated_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0),
        }
    }
}

impl From<&Team> for TeamRow {
    fn from(team: &Team) -> Self {
        TeamRow {
            id: if team.id.is_empty() {
                None
            } else {
                Some(team.id.clone())
            },
            name: team.name.clone(),
            owner_id: team.owner_id.clone(),
            description: team.description.clone(),
            key_verification: team.key_verification.clone(),
            key_version: team.key_version as i32,
            created_at: None,
            updated_at: None,
        }
    }
}

/// team_members 表记录
#[derive(Debug, Serialize, Deserialize)]
struct TeamMemberRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    team_id: String,
    user_id: String,
    #[serde(default = "default_member_role")]
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    joined_at: Option<String>,
}

fn default_member_role() -> String {
    "member".to_string()
}

impl From<TeamMemberRow> for TeamMember {
    fn from(row: TeamMemberRow) -> Self {
        TeamMember {
            id: row.id.unwrap_or_default(),
            team_id: row.team_id,
            user_id: row.user_id,
            role: match row.role.as_str() {
                "owner" => TeamRole::Owner,
                "admin" => TeamRole::Admin,
                _ => TeamRole::Member,
            },
            joined_at: row
                .joined_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0),
        }
    }
}

impl From<&TeamMember> for TeamMemberRow {
    fn from(member: &TeamMember) -> Self {
        TeamMemberRow {
            id: if member.id.is_empty() {
                None
            } else {
                Some(member.id.clone())
            },
            team_id: member.team_id.clone(),
            user_id: member.user_id.clone(),
            role: member.role.to_string(),
            joined_at: None,
        }
    }
}

/// `list_team_members_with_email` 返回的一行
///
/// 该 RPC 只返回成员本身，不带 team_id，团队 ID 由调用方补齐。
#[derive(Debug, Deserialize)]
struct TeamMemberWithEmailRow {
    id: String,
    user_id: String,
    email: Option<String>,
    #[serde(default = "default_member_role")]
    role: String,
    #[serde(default)]
    joined_at: Option<String>,
}

impl TeamMemberWithEmailRow {
    fn into_member(self, team_id: &str) -> TeamMemberWithEmail {
        TeamMemberWithEmail {
            id: self.id,
            team_id: team_id.to_string(),
            user_id: self.user_id,
            email: self.email.unwrap_or_default(),
            role: parse_team_role(&self.role),
            joined_at: parse_timestamp_millis(self.joined_at.as_deref()),
        }
    }
}

/// `create_team_with_owner` 的 RPC 入参
#[derive(Debug, Serialize)]
struct CreateTeamWithOwnerPayload<'a> {
    p_name: &'a str,
    p_description: Option<&'a str>,
}

/// `add_team_member_by_email` 的 RPC 入参
#[derive(Debug, Serialize)]
struct AddTeamMemberByEmailPayload<'a> {
    p_team_id: &'a str,
    p_email: &'a str,
    p_role: &'a str,
}

/// `list_team_members_with_email` 的 RPC 入参
#[derive(Debug, Serialize)]
struct ListTeamMembersWithEmailPayload<'a> {
    p_team_id: &'a str,
}

/// `update_team_member_role` 的 RPC 入参
#[derive(Debug, Serialize)]
struct UpdateTeamMemberRolePayload<'a> {
    p_member_id: &'a str,
    p_role: &'a str,
}

/// `remove_team_member` 的 RPC 入参
#[derive(Debug, Serialize)]
struct RemoveTeamMemberPayload<'a> {
    p_member_id: &'a str,
}

/// 团队资料更新入参
///
/// `description` 显式序列化为 null，表示「清空描述」，与
/// `SyncDataUpdatePayload` 处理 team 归属的语义一致。
#[derive(Debug, Serialize)]
struct TeamProfileUpdatePayload<'a> {
    name: &'a str,
    description: Option<&'a str>,
}

/// 把服务端角色标识解析成 `TeamRole`，未知值按 member 处理
fn parse_team_role(role: &str) -> TeamRole {
    match role {
        "owner" => TeamRole::Owner,
        "admin" => TeamRole::Admin,
        _ => TeamRole::Member,
    }
}

/// 把 PostgREST 返回的 RFC3339 时间解析成毫秒时间戳
fn parse_timestamp_millis(value: Option<&str>) -> i64 {
    value
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

/// 从 RPC 返回的 JSON 里取出 uuid 标量
///
/// PostgREST 对返回单个标量的函数直接返回裸值（如 `"uuid"`）；部分版本
/// 会包成 `[{"create_team_with_owner": "uuid"}]` 或对象，这里都兼容。
fn parse_rpc_uuid(value: &serde_json::Value, key: &str) -> Option<String> {
    match value {
        serde_json::Value::String(id) if !id.trim().is_empty() => Some(id.clone()),
        serde_json::Value::Array(items) => items.iter().find_map(|item| parse_rpc_uuid(item, key)),
        serde_json::Value::Object(map) => {
            if let Some(id) = map
                .get(key)
                .and_then(|id| id.as_str())
                .filter(|id| !id.trim().is_empty())
            {
                return Some(id.to_string());
            }
            map.values().find_map(|value| parse_rpc_uuid(value, key))
        }
        _ => None,
    }
}

/// 从 PostgREST 错误响应里提取可读信息
///
/// RPC 抛 `RAISE EXCEPTION` 时返回
/// `{"code":"P0001","message":"...","details":null,"hint":null}`，
/// 这里优先取 `message`，让上层能按服务端原文做中文映射。
fn rpc_error_message(body: &str) -> String {
    let body = body.trim();

    if body.is_empty() {
        return "服务端未返回错误详情".to_string();
    }

    let parsed_message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(|message| message.as_str())
                .map(str::trim)
                .filter(|message| !message.is_empty())
                .map(str::to_string)
        });
    if let Some(message) = parsed_message {
        return message;
    }

    SupabaseClient::truncate_error_body(body)
}

#[async_trait]
impl CloudApiClient for SupabaseClient {
    fn environment_id(&self) -> &str {
        self.config.project_url.trim_end_matches('/')
    }

    // ========================================================================
    // 认证相关
    // ========================================================================

    async fn sign_in_with_password(
        &self,
        email: &str,
        password: &str,
    ) -> Result<AuthResponse, CloudApiError> {
        #[derive(Serialize)]
        struct SignInRequest<'a> {
            email: &'a str,
            password: &'a str,
        }

        let url = self.auth_url("/token?grant_type=password");
        let body = SignInRequest { email, password };
        let headers = self.common_headers();

        let (status, result) = self
            .post_json::<SupabaseAuthResponse, _>(&url, headers, &body)
            .await?;

        if status.is_success() {
            let auth = result.map_err(|e| CloudApiError::ParseError(e))?;

            // 保存认证状态
            let expires_at = auth.expires_at.unwrap_or_else(|| {
                auth.expires_in
                    .map(|e| chrono::Utc::now().timestamp() + e)
                    .unwrap_or(0)
            });

            self.set_auth_with_expiry(
                auth.access_token.clone(),
                auth.refresh_token.clone(),
                auth.user.id.clone(),
                expires_at,
            );

            info!(
                "[supabase] sign_in_with_password success: user_id={} expires_at={}",
                auth.user.id, expires_at
            );

            Ok(AuthResponse {
                user_id: auth.user.id,
                email: auth.user.email.unwrap_or_default(),
                access_token: auth.access_token,
                refresh_token: auth.refresh_token,
                expires_at,
            })
        } else {
            let error_msg = match result {
                Err(e) => {
                    // 尝试解析错误响应
                    serde_json::from_str::<SupabaseError>(&e)
                        .ok()
                        .and_then(|err| err.error_description.or(err.message).or(err.error))
                        .unwrap_or_else(|| "认证失败".to_string())
                }
                Ok(_) => "认证失败".to_string(),
            };
            Err(CloudApiError::AuthenticationFailed(error_msg))
        }
    }

    async fn sign_in_with_oauth(
        &self,
        provider: &str,
        redirect_url: &str,
    ) -> Result<OAuthResponse, CloudApiError> {
        // 构建 OAuth 授权 URL
        let auth_url = format!(
            "{}/auth/v1/authorize?provider={}&redirect_to={}",
            self.config.project_url,
            provider,
            Self::url_encode(redirect_url)
        );

        Ok(OAuthResponse { auth_url })
    }

    async fn sign_up(&self, email: &str, password: &str) -> Result<AuthResponse, CloudApiError> {
        #[derive(Serialize)]
        struct SignUpRequest<'a> {
            email: &'a str,
            password: &'a str,
        }

        let url = self.auth_url("/signup");
        let body = SignUpRequest { email, password };
        let headers = self.common_headers();

        let (status, result) = self
            .post_json::<SupabaseSignUpResponse, _>(&url, headers, &body)
            .await?;

        if status.is_success() {
            let auth = result.map_err(|e| CloudApiError::ParseError(e))?;

            // 检查是否有 token（邮箱确认关闭时会直接返回 token）
            match (auth.access_token, auth.refresh_token) {
                (Some(access_token), Some(refresh_token)) => {
                    // 有 token，直接登录成功
                    let expires_at = auth.expires_at.unwrap_or_else(|| {
                        auth.expires_in
                            .map(|e| chrono::Utc::now().timestamp() + e)
                            .unwrap_or(0)
                    });

                    self.set_auth_with_expiry(
                        access_token.clone(),
                        refresh_token.clone(),
                        auth.user.id.clone(),
                        expires_at,
                    );

                    Ok(AuthResponse {
                        user_id: auth.user.id,
                        email: auth.user.email.unwrap_or_default(),
                        access_token,
                        refresh_token,
                        expires_at,
                    })
                }
                _ => {
                    // 没有 token，需要邮箱确认
                    Err(CloudApiError::EmailConfirmationRequired(
                        auth.user.email.unwrap_or_else(|| email.to_string()),
                    ))
                }
            }
        } else {
            let error_msg = match result {
                Err(e) => {
                    // 尝试解析错误响应
                    serde_json::from_str::<SupabaseError>(&e)
                        .ok()
                        .and_then(|err| err.error_description.or(err.message).or(err.error))
                        .unwrap_or_else(|| "注册失败".to_string())
                }
                Ok(_) => "注册失败".to_string(),
            };
            Err(CloudApiError::AuthenticationFailed(error_msg))
        }
    }

    async fn sign_out(&self) -> Result<(), CloudApiError> {
        let headers = self.auth_headers()?;
        let url = self.auth_url("/logout");

        let request = self.build_request(Method::POST, &url, headers, None)?;
        let _ = self.send_request(request).await?;

        self.clear_auth();
        Ok(())
    }

    async fn get_current_user(&self) -> Result<Option<UserInfo>, CloudApiError> {
        let url = self.auth_url("/user");
        debug!("[supabase] get_current_user: GET {}", url);

        // 主动检查 token 是否即将过期
        if self.is_token_expiring_soon() {
            info!("[supabase] proactive token refresh before get_current_user");
            self.ensure_token_valid().await?;
        }

        // 使用带重试的 GET 请求
        let result = async {
            let headers = match self.auth_headers() {
                Ok(h) => h,
                Err(_) => {
                    debug!("[supabase] get_current_user skipped: not authenticated");
                    return Ok(None);
                }
            };
            let (status, result) = self.get_json::<SupabaseUser>(&url, headers).await?;

            if status == StatusCode::UNAUTHORIZED {
                warn!("[supabase] get_current_user 401, refreshing token");
                // 尝试刷新 token 并重试
                self.ensure_token_valid().await?;
                let retry_headers = self.auth_headers()?;
                let (retry_status, retry_result) =
                    self.get_json::<SupabaseUser>(&url, retry_headers).await?;
                Ok::<_, CloudApiError>(Some((retry_status, retry_result)))
            } else {
                Ok(Some((status, result)))
            }
        }
        .await?;

        let Some((status, result)) = result else {
            return Ok(None);
        };

        if status.is_success() {
            let user = result.map_err(|e| CloudApiError::ParseError(e))?;
            Ok(Some(user_info_from_supabase_user(user)))
        } else if status == StatusCode::UNAUTHORIZED {
            // 重试后仍然 401
            self.clear_auth();
            self.notify_session_expired();
            Ok(None)
        } else {
            Err(CloudApiError::ServerError(format!(
                "获取用户信息失败: {}",
                status
            )))
        }
    }

    async fn refresh_token(&self, refresh_token: &str) -> Result<AuthResponse, CloudApiError> {
        info!("[supabase] refresh_token (trait): entering singleflight refresh");
        self.refresh_token_singleflight(Some(refresh_token.to_string()))
            .await
    }

    async fn sign_in_with_otp(&self, email: &str) -> Result<(), CloudApiError> {
        #[derive(Serialize)]
        struct OtpRequest<'a> {
            email: &'a str,
        }

        let url = self.auth_url("/otp");
        let body = OtpRequest { email };
        let headers = self.common_headers();

        let (status, result) = self
            .post_json::<serde_json::Value, _>(&url, headers, &body)
            .await?;

        if status.is_success() {
            Ok(())
        } else {
            let error_msg = match result {
                Err(e) => serde_json::from_str::<SupabaseError>(&e)
                    .ok()
                    .and_then(|err| err.error_description.or(err.message).or(err.error))
                    .unwrap_or_else(|| "发送验证码失败".to_string()),
                Ok(_) => "发送验证码失败".to_string(),
            };
            Err(CloudApiError::AuthenticationFailed(error_msg))
        }
    }

    async fn verify_otp(&self, email: &str, token: &str) -> Result<AuthResponse, CloudApiError> {
        #[derive(Serialize)]
        struct VerifyOtpRequest<'a> {
            email: &'a str,
            token: &'a str,
            #[serde(rename = "type")]
            otp_type: &'a str,
        }

        let url = self.auth_url("/verify");
        info!("[supabase] verify_otp: email={}", email);
        let body = VerifyOtpRequest {
            email,
            token,
            otp_type: "email",
        };
        let headers = self.common_headers();

        let (status, result) = self
            .post_json::<SupabaseAuthResponse, _>(&url, headers, &body)
            .await?;

        if status.is_success() {
            let auth = result.map_err(|e| CloudApiError::ParseError(e))?;

            let expires_at = auth.expires_at.unwrap_or_else(|| {
                auth.expires_in
                    .map(|e| chrono::Utc::now().timestamp() + e)
                    .unwrap_or(0)
            });

            self.set_auth_with_expiry(
                auth.access_token.clone(),
                auth.refresh_token.clone(),
                auth.user.id.clone(),
                expires_at,
            );

            info!(
                "[supabase] verify_otp success: user_id={} expires_at={}",
                auth.user.id, expires_at
            );

            Ok(AuthResponse {
                user_id: auth.user.id,
                email: auth.user.email.unwrap_or_default(),
                access_token: auth.access_token,
                refresh_token: auth.refresh_token,
                expires_at,
            })
        } else {
            let error_msg = match result {
                Err(e) => serde_json::from_str::<SupabaseError>(&e)
                    .ok()
                    .and_then(|err| err.error_description.or(err.message).or(err.error))
                    .unwrap_or_else(|| "验证码验证失败".to_string()),
                Ok(_) => "验证码验证失败".to_string(),
            };
            Err(CloudApiError::AuthenticationFailed(error_msg))
        }
    }

    // ========================================================================
    // 用户配置相关
    // ========================================================================

    async fn get_user_config(&self) -> Result<Option<CloudUserConfig>, CloudApiError> {
        let url = format!("{}?&select=*", self.rest_url("user_configs"),);

        let (status, result) = self.get_json_with_retry::<Vec<UserConfigRow>>(&url).await?;

        if status.is_success() {
            let rows = result.map_err(|e| CloudApiError::ParseError(e))?;

            Ok(rows.into_iter().next().map(|row| CloudUserConfig {
                user_id: row.user_id,
                key_verification: row.key_verification,
                key_version: row.key_version as u32,
                updated_at: row
                    .updated_at
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                    .map(|dt| dt.timestamp_millis())
                    .unwrap_or(0),
            }))
        } else {
            Err(CloudApiError::ServerError(format!(
                "获取用户配置失败: {}",
                status
            )))
        }
    }

    async fn save_user_config(&self, config: &CloudUserConfig) -> Result<(), CloudApiError> {
        let user_id = self.get_user_id().ok_or(CloudApiError::NotAuthenticated)?;

        let row = UserConfigRow {
            id: None,
            user_id: user_id.clone(),
            key_verification: config.key_verification.clone(),
            key_version: config.key_version as i32,
            updated_at: None,
        };

        // 使用 upsert（插入或更新）
        // PostgREST upsert 需要指定冲突列和 Prefer 头
        let url = format!("{}?on_conflict=user_id", self.rest_url("user_configs"));
        let extra_headers = vec![("Prefer", "resolution=merge-duplicates".to_string())];

        let (status, _) = self
            .post_json_with_retry::<serde_json::Value, _>(&url, extra_headers, &row)
            .await?;

        if status.is_success() || status == StatusCode::CREATED {
            Ok(())
        } else {
            Err(CloudApiError::ServerError("保存用户配置失败".to_string()))
        }
    }

    // ========================================================================
    // 订阅相关
    // ========================================================================

    async fn get_subscription(&self) -> Result<Option<SubscriptionInfo>, CloudApiError> {
        let url = format!("{}?&select=*", self.rest_url("user_subscriptions"));

        let (status, result) = self
            .get_json_with_retry::<Vec<SubscriptionRow>>(&url)
            .await?;

        if status.is_success() {
            let rows = result.map_err(|e| CloudApiError::ParseError(e))?;
            Ok(rows.into_iter().next().map(SubscriptionInfo::from))
        } else {
            Err(CloudApiError::ServerError(format!(
                "获取订阅信息失败: {}",
                status
            )))
        }
    }

    // ========================================================================
    // 连接数据同步
    // ========================================================================

    async fn list_models(&self) -> Result<Vec<String>, CloudApiError> {
        let url = format!(
            "{}?select=model,enabled&enabled=eq.true&order=created_at.desc",
            self.rest_url("model_list"),
        );

        let (status, result) = self.get_json_with_retry::<Vec<ModelListRow>>(&url).await?;

        if status.is_success() {
            let rows = result.map_err(CloudApiError::ParseError)?;
            Ok(rows.into_iter().map(String::from).collect())
        } else {
            Err(CloudApiError::ServerError(format!(
                "获取模型列表失败: {}",
                status
            )))
        }
    }

    // ========================================================================
    // 统一同步数据（sync_data）
    // ========================================================================

    async fn list_sync_data(
        &self,
        data_type: Option<&str>,
        team_id: Option<&str>,
        since: Option<i64>,
    ) -> Result<Vec<CloudSyncData>, CloudApiError> {
        let mut base_url = format!("{}?order=updated_at.desc", self.rest_url("sync_data"));

        if let Some(dt) = data_type {
            base_url.push_str(&format!("&data_type=eq.{}", dt));
        }

        match team_id {
            Some(tid) => base_url.push_str(&format!("&team_id=eq.{}", tid)),
            None => {} // RLS 自动过滤
        }

        if let Some(ts) = since {
            if let Some(dt) = chrono::DateTime::from_timestamp_millis(ts) {
                base_url.push_str(&format!("&updated_at=gte.{}", dt.to_rfc3339()));
            }
        }

        // PostgREST 默认单页最多返回 1000 行，超出即静默截断——数量大的类型
        // （收藏路径、执行历史等）会「永远同步不到旧数据」。这里用 offset/limit
        // 分页循环拉全量：返回不足一页说明已到末尾。
        const PAGE_SIZE: usize = 1000;
        let mut all_rows: Vec<SyncDataRow> = Vec::new();
        let mut offset = 0usize;

        loop {
            let url = format!("{}&limit={}&offset={}", base_url, PAGE_SIZE, offset);
            let (status, result) = self.get_json_with_retry::<Vec<SyncDataRow>>(&url).await?;

            if !status.is_success() {
                let error_body = Self::format_error_summary(&result);
                warn!(
                    status = status.as_u16(),
                    url = %url,
                    data_type = ?data_type,
                    team_id = ?team_id,
                    since = ?since,
                    error_body = %error_body,
                    "获取同步数据失败"
                );
                return Err(CloudApiError::ServerError("获取同步数据失败".to_string()));
            }

            let rows = result.map_err(|e| CloudApiError::ParseError(e))?;
            let fetched = rows.len();
            all_rows.extend(rows);

            if fetched < PAGE_SIZE {
                break;
            }
            offset += PAGE_SIZE;
        }

        Ok(all_rows.into_iter().map(|r| r.into()).collect())
    }

    async fn create_sync_data(&self, data: &CloudSyncData) -> Result<CloudSyncData, CloudApiError> {
        let url = self.rest_url("sync_data");
        let row = SyncDataRow::from(data);
        let extra_headers = vec![("Prefer", "return=representation".to_string())];

        let (status, result) = self
            .post_json_with_retry::<Vec<SyncDataRow>, _>(&url, extra_headers, &row)
            .await?;

        if status.is_success() {
            let rows = result.map_err(|e| CloudApiError::ParseError(e))?;
            rows.into_iter()
                .next()
                .map(|r| r.into())
                .ok_or_else(|| CloudApiError::ParseError("响应为空".to_string()))
        } else {
            Err(CloudApiError::ServerError("创建同步数据失败".to_string()))
        }
    }

    async fn update_sync_data(&self, data: &CloudSyncData) -> Result<CloudSyncData, CloudApiError> {
        // 乐观并发控制：通过 version 字段确保不覆盖其他修改
        let url = format!(
            "{}?id=eq.{}&version=eq.{}",
            self.rest_url("sync_data"),
            data.id,
            data.version
        );

        let payload = SyncDataUpdatePayload::from(data);

        let extra_headers = vec![("Prefer", "return=representation".to_string())];

        let (status, result) = self
            .patch_json_with_retry::<Vec<SyncDataRow>, _>(&url, extra_headers, &payload)
            .await?;

        if status.is_success() {
            let rows = result.map_err(|e| CloudApiError::ParseError(e))?;
            if let Some(row) = rows.into_iter().next() {
                validate_sync_data_update(data, row)
            } else {
                Err(CloudApiError::Conflict(
                    "版本冲突，数据已被其他客户端修改".to_string(),
                ))
            }
        } else if status == StatusCode::CONFLICT || status.as_u16() == 409 {
            Err(CloudApiError::Conflict(
                "版本冲突，数据已被其他客户端修改".to_string(),
            ))
        } else {
            Err(CloudApiError::ServerError("更新同步数据失败".to_string()))
        }
    }

    async fn delete_sync_data(&self, id: &str) -> Result<(), CloudApiError> {
        // 软删除：设置 deleted_at
        let url = format!("{}?id=eq.{}", self.rest_url("sync_data"), id);

        #[derive(Serialize)]
        struct SoftDelete {
            deleted_at: String,
        }

        let payload = SoftDelete {
            deleted_at: chrono::Utc::now().to_rfc3339(),
        };

        let headers = vec![("Prefer", "return=representation".to_string())];
        let (status, result) = self
            .patch_json_with_retry::<Vec<SyncDataRow>, _>(&url, headers, &payload)
            .await?;

        if status.is_success() {
            let rows = result.map_err(CloudApiError::ParseError)?;
            match rows.len() {
                1 => Ok(()),
                0 => Err(CloudApiError::Conflict(
                    "删除目标不存在或当前账号无权限".to_string(),
                )),
                count => Err(CloudApiError::ParseError(format!(
                    "删除同步数据返回了 {count} 条记录"
                ))),
            }
        } else {
            Err(CloudApiError::ServerError("删除同步数据失败".to_string()))
        }
    }

    // ========================================================================
    // 团队读取
    // ========================================================================

    async fn list_teams(&self) -> Result<Vec<Team>, CloudApiError> {
        let url = format!("{}?order=updated_at.desc", self.rest_url("teams"));
        let (status, result) = self.get_json_with_retry::<Vec<TeamRow>>(&url).await?;

        if status.is_success() {
            let rows = result.map_err(|e| CloudApiError::ParseError(e))?;
            Ok(rows.into_iter().map(|r| r.into()).collect())
        } else {
            let error_body = Self::format_error_summary(&result);
            warn!(
                status = status.as_u16(),
                url = %url,
                error_body = %error_body,
                "获取团队列表失败"
            );
            Err(CloudApiError::ServerError("获取团队列表失败".to_string()))
        }
    }

    async fn list_team_members(&self, team_id: &str) -> Result<Vec<TeamMember>, CloudApiError> {
        let url = format!(
            "{}?team_id=eq.{}&order=joined_at.asc",
            self.rest_url("team_members"),
            team_id
        );
        let (status, result) = self.get_json_with_retry::<Vec<TeamMemberRow>>(&url).await?;

        if status.is_success() {
            let rows = result.map_err(|e| CloudApiError::ParseError(e))?;
            Ok(rows.into_iter().map(|r| r.into()).collect())
        } else {
            Err(CloudApiError::ServerError("获取团队成员失败".to_string()))
        }
    }

    async fn list_current_user_team_members(&self) -> Result<Vec<TeamMember>, CloudApiError> {
        let user_id = self.get_user_id().ok_or(CloudApiError::NotAuthenticated)?;
        let url = format!(
            "{}?user_id=eq.{}&order=joined_at.asc",
            self.rest_url("team_members"),
            user_id
        );
        let (status, result) = self.get_json_with_retry::<Vec<TeamMemberRow>>(&url).await?;

        if status.is_success() {
            let rows = result.map_err(CloudApiError::ParseError)?;
            Ok(rows.into_iter().map(Into::into).collect())
        } else {
            let error_body = Self::format_error_summary(&result);
            warn!(
                status = status.as_u16(),
                url = %url,
                error_body = %error_body,
                "获取当前用户团队角色失败"
            );
            Err(CloudApiError::ServerError(
                "获取当前用户团队角色失败".to_string(),
            ))
        }
    }

    async fn initialize_team_key(&self, team: &Team) -> Result<Team, CloudApiError> {
        let key_verification = team
            .key_verification
            .as_deref()
            .ok_or_else(|| CloudApiError::ServerError("团队密钥验证数据为空".to_string()))?;
        let url = format!(
            "{}?id=eq.{}&key_verification=is.null",
            self.rest_url("teams"),
            team.id
        );

        #[derive(Serialize)]
        struct InitializeTeamKeyPayload<'a> {
            key_verification: &'a str,
            key_version: i32,
        }

        let payload = InitializeTeamKeyPayload {
            key_verification,
            key_version: team.key_version as i32,
        };
        let extra_headers = vec![("Prefer", "return=representation".to_string())];
        let (status, result) = self
            .patch_json_with_retry::<Vec<TeamRow>, _>(&url, extra_headers, &payload)
            .await?;

        if status.is_success() {
            let rows = result.map_err(CloudApiError::ParseError)?;
            rows.into_iter().next().map(Team::from).ok_or_else(|| {
                CloudApiError::Conflict("团队密钥已初始化，请刷新团队列表后重试".to_string())
            })
        } else if status == StatusCode::CONFLICT || status.as_u16() == 409 {
            Err(CloudApiError::Conflict(
                "团队密钥初始化冲突，请刷新团队列表后重试".to_string(),
            ))
        } else {
            let error_body = Self::format_error_summary(&result);
            Err(CloudApiError::ServerError(format!(
                "团队密钥初始化失败: {}",
                error_body
            )))
        }
    }

    async fn rotate_team_key(
        &self,
        team: &Team,
        records: &[CloudSyncData],
    ) -> Result<(), CloudApiError> {
        let url = format!("{}/rest/v1/rpc/rotate_team_key", self.config.project_url);

        #[derive(Serialize)]
        struct RotateRecord<'a> {
            id: &'a str,
            version: u32,
            encrypted_data: &'a str,
            key_version: u32,
            checksum: &'a str,
            deleted_at: Option<String>,
        }

        #[derive(Serialize)]
        struct RotatePayload<'a> {
            p_team_id: &'a str,
            p_key_verification: &'a str,
            p_key_version: u32,
            p_records: Vec<RotateRecord<'a>>,
        }

        let key_verification = team
            .key_verification
            .as_deref()
            .ok_or_else(|| CloudApiError::ServerError("团队密钥验证数据为空".to_string()))?;
        let records = records
            .iter()
            .map(|record| RotateRecord {
                id: &record.id,
                version: record.version,
                encrypted_data: &record.encrypted_data,
                key_version: record.key_version,
                checksum: &record.checksum,
                deleted_at: record.deleted_at.and_then(|ts| {
                    chrono::DateTime::from_timestamp_millis(ts).map(|dt| dt.to_rfc3339())
                }),
            })
            .collect();
        let payload = RotatePayload {
            p_team_id: &team.id,
            p_key_verification: key_verification,
            p_key_version: team.key_version,
            p_records: records,
        };

        let (status, result) = self
            .post_json_with_retry::<serde_json::Value, _>(&url, vec![], &payload)
            .await?;

        if status.is_success() {
            Ok(())
        } else if status == StatusCode::CONFLICT || status.as_u16() == 409 {
            Err(CloudApiError::Conflict(
                "团队密钥轮换冲突，请重新同步后再试".to_string(),
            ))
        } else {
            let error_body = Self::format_error_summary(&result);
            Err(CloudApiError::ServerError(format!(
                "团队密钥轮换失败: {}",
                error_body
            )))
        }
    }

    // ========================================================================
    // 团队管理（写操作）
    // ========================================================================

    async fn create_team_with_owner(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> Result<String, CloudApiError> {
        let url = format!(
            "{}/rest/v1/rpc/create_team_with_owner",
            self.config.project_url
        );
        let payload = CreateTeamWithOwnerPayload {
            p_name: name,
            p_description: description,
        };

        let (status, body) = self.post_raw_with_retry(&url, vec![], &payload).await?;

        if !status.is_success() {
            let message = rpc_error_message(&body);
            warn!(
                status = status.as_u16(),
                url = %url,
                error = %message,
                "创建团队失败"
            );
            return Err(CloudApiError::ServerError(message));
        }

        let value = serde_json::from_str::<serde_json::Value>(&body)
            .map_err(|e| CloudApiError::ParseError(format!("创建团队响应不是合法 JSON: {e}")))?;
        parse_rpc_uuid(&value, "create_team_with_owner")
            .ok_or_else(|| CloudApiError::ParseError("创建团队响应缺少团队 ID".to_string()))
    }

    async fn update_team_profile(
        &self,
        team_id: &str,
        name: &str,
        description: Option<&str>,
    ) -> Result<Team, CloudApiError> {
        let url = format!("{}?id=eq.{}", self.rest_url("teams"), team_id);
        let payload = TeamProfileUpdatePayload { name, description };
        let extra_headers = vec![("Prefer", "return=representation".to_string())];

        let (status, result) = self
            .patch_json_with_retry::<Vec<TeamRow>, _>(&url, extra_headers, &payload)
            .await?;

        if status.is_success() {
            let rows = result.map_err(CloudApiError::ParseError)?;
            // RLS 只放行 owner：越权时是一行都没改到的空数组，不能当成功
            return rows.into_iter().next().map(Team::from).ok_or_else(|| {
                CloudApiError::Conflict("你不是团队所有者，无法修改团队资料".to_string())
            });
        }

        if status == StatusCode::CONFLICT || status.as_u16() == 409 {
            return Err(CloudApiError::Conflict(
                "团队资料已被其他成员修改，请刷新后重试".to_string(),
            ));
        }

        let error_body = Self::format_error_summary(&result);
        warn!(
            status = status.as_u16(),
            url = %url,
            error_body = %error_body,
            "更新团队资料失败"
        );
        Err(CloudApiError::ServerError(format!(
            "更新团队资料失败: {}",
            error_body
        )))
    }

    async fn add_team_member_by_email(
        &self,
        team_id: &str,
        email: &str,
        role: TeamRole,
    ) -> Result<String, CloudApiError> {
        let url = format!(
            "{}/rest/v1/rpc/add_team_member_by_email",
            self.config.project_url
        );
        let payload = AddTeamMemberByEmailPayload {
            p_team_id: team_id,
            p_email: email,
            p_role: role.as_str(),
        };

        let (status, body) = self.post_raw_with_retry(&url, vec![], &payload).await?;

        if !status.is_success() {
            let message = rpc_error_message(&body);
            warn!(
                status = status.as_u16(),
                url = %url,
                error = %message,
                "添加团队成员失败"
            );
            return Err(CloudApiError::ServerError(message));
        }

        let value = serde_json::from_str::<serde_json::Value>(&body).map_err(|e| {
            CloudApiError::ParseError(format!("添加团队成员响应不是合法 JSON: {e}"))
        })?;
        parse_rpc_uuid(&value, "add_team_member_by_email")
            .ok_or_else(|| CloudApiError::ParseError("添加团队成员响应缺少成员 ID".to_string()))
    }

    async fn list_team_members_with_email(
        &self,
        team_id: &str,
    ) -> Result<Vec<TeamMemberWithEmail>, CloudApiError> {
        let url = format!(
            "{}/rest/v1/rpc/list_team_members_with_email",
            self.config.project_url
        );
        let payload = ListTeamMembersWithEmailPayload { p_team_id: team_id };

        let (status, body) = self.post_raw_with_retry(&url, vec![], &payload).await?;

        if !status.is_success() {
            let message = rpc_error_message(&body);
            warn!(
                status = status.as_u16(),
                url = %url,
                error = %message,
                "获取团队成员列表失败"
            );
            return Err(CloudApiError::ServerError(message));
        }

        let rows: Vec<TeamMemberWithEmailRow> = serde_json::from_str(&body)
            .map_err(|e| CloudApiError::ParseError(format!("团队成员列表解析失败: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|row| row.into_member(team_id))
            .collect())
    }

    async fn set_team_member_role(
        &self,
        team_id: &str,
        member_id: &str,
        role: TeamRole,
    ) -> Result<(), CloudApiError> {
        let url = format!(
            "{}/rest/v1/rpc/update_team_member_role",
            self.config.project_url
        );
        let payload = UpdateTeamMemberRolePayload {
            p_member_id: member_id,
            p_role: role.as_str(),
        };

        let (status, body) = self.post_raw_with_retry(&url, vec![], &payload).await?;

        if status.is_success() {
            return Ok(());
        }

        let message = rpc_error_message(&body);
        warn!(
            status = status.as_u16(),
            team_id = team_id,
            member_id = member_id,
            role = role.as_str(),
            error = %message,
            "修改团队成员角色失败"
        );
        Err(CloudApiError::ServerError(message))
    }

    async fn remove_team_member(
        &self,
        team_id: &str,
        member_id: &str,
    ) -> Result<(), CloudApiError> {
        let url = format!("{}/rest/v1/rpc/remove_team_member", self.config.project_url);
        let payload = RemoveTeamMemberPayload {
            p_member_id: member_id,
        };

        let (status, body) = self.post_raw_with_retry(&url, vec![], &payload).await?;

        if status.is_success() {
            return Ok(());
        }

        let message = rpc_error_message(&body);
        warn!(
            status = status.as_u16(),
            team_id = team_id,
            member_id = member_id,
            error = %message,
            "移除团队成员失败"
        );
        Err(CloudApiError::ServerError(message))
    }

    async fn leave_team(&self, team_id: &str) -> Result<(), CloudApiError> {
        let user_id = self.get_user_id().ok_or(CloudApiError::NotAuthenticated)?;
        let url = format!(
            "{}?team_id=eq.{}&user_id=eq.{}",
            self.rest_url("team_members"),
            Self::url_encode(team_id),
            Self::url_encode(&user_id)
        );
        // RLS 对无权限的 DELETE 往往只返回 0 行而不是错误；要求 PostgREST
        // 回传被删记录，避免把“什么都没删”误报成退出成功。
        let headers = vec![("Prefer", "return=representation".to_string())];
        let (status, body) = self.delete_with_retry(&url, headers).await?;

        if !status.is_success() {
            let message = rpc_error_message(&body);
            warn!(
                status = status.as_u16(),
                team_id = team_id,
                user_id = user_id,
                error = %message,
                "退出团队失败"
            );
            return Err(CloudApiError::ServerError(message));
        }

        let deleted_rows = if body.trim().is_empty() {
            0
        } else {
            serde_json::from_str::<Vec<serde_json::Value>>(&body)
                .map_err(|error| {
                    CloudApiError::ParseError(format!("退出团队响应解析失败: {error}"))
                })?
                .len()
        };
        if deleted_rows == 0 {
            return Err(CloudApiError::Conflict(
                "你不是该团队成员，或没有退出该团队的权限".to_string(),
            ));
        }

        Ok(())
    }

    // ========================================================================
    // AI 聊天
    // ========================================================================

    async fn chat(&self, request: &ChatRequest) -> Result<String, CloudApiError> {
        let url = self.functions_url("ai-proxy");

        // 使用 serde_json::Value 手动解析，兼容 content 为字符串或数组两种格式
        let (status, response) = self
            .post_json_with_retry::<serde_json::Value, ChatRequest>(&url, vec![], request)
            .await?;

        let json_val = response.map_err(|e| CloudApiError::ParseError(e))?;

        if !status.is_success() {
            return Err(CloudApiError::ServerError("接口请求失败".to_string()));
        }

        // 从顶层 content 字段取值（部分代理会填充此字段）
        if let Some(content) = json_val.get("content").and_then(|v| v.as_str()) {
            if !content.is_empty() {
                return Ok(content.to_string());
            }
        }

        // 从 choices[0].message 中提取
        let choices = json_val.get("choices").and_then(|v| v.as_array());
        let Some(choices) = choices else {
            return Ok(String::new());
        };
        let Some(first_choice) = choices.first() else {
            return Ok(String::new());
        };
        let Some(message) = first_choice.get("message") else {
            return Ok(String::new());
        };

        // content 可能是字符串（OpenAI 标准格式）或数组（多模态格式）
        if let Some(content) = message.get("content") {
            if let Some(text) = content.as_str() {
                return Ok(text.to_string());
            }
            if let Some(arr) = content.as_array() {
                for block in arr {
                    if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                            return Ok(text.to_string());
                        }
                    }
                }
            }
        }

        // 按优先级尝试 reasoning 字段
        for key in &["reasoning_content", "reasoning", "thought", "thinking"] {
            if let Some(val) = message.get(*key).and_then(|v| v.as_str()) {
                if !val.is_empty() {
                    return Ok(val.to_string());
                }
            }
        }

        Ok(String::new())
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, CloudApiError> {
        // 设置 stream = true
        let mut stream_request = request.clone();
        stream_request.stream = Some(true);

        let url = self.functions_url("ai-proxy");
        let response = self.post_stream_with_retry(&url, &stream_request).await?;

        let body = response.into_body();

        // 创建 SSE 解析流
        let stream = stream::unfold((body, String::new()), |(mut body, mut buffer)| async move {
            let mut chunk = vec![0u8; 4096];
            match body.read(&mut chunk).await {
                Ok(0) => None, // EOF
                Ok(n) => {
                    buffer.push_str(&String::from_utf8_lossy(&chunk[..n]));

                    // 解析 SSE 事件
                    let mut results = Vec::new();
                    while let Some(pos) = buffer.find("\n\n") {
                        let event = buffer[..pos].to_string();
                        buffer = buffer[pos + 2..].to_string();

                        // 解析 data: 前缀
                        for line in event.lines() {
                            if let Some(data) = line.strip_prefix("data: ") {
                                if data == "[DONE]" {
                                    continue;
                                }
                                // 直接解析为 StreamingResponse
                                if let Ok(mut response) =
                                    serde_json::from_str::<StreamingResponse>(data)
                                {
                                    if response.choices.is_empty() {
                                        continue;
                                    }
                                    // 按优先级获取内容：content > reasoning_content > reasoning > thought > thinking
                                    if response.content.is_empty() {
                                        if let Some(choice) = response.choices.first() {
                                            let content = choice
                                                .delta
                                                .content
                                                .as_ref()
                                                .filter(|s| !s.is_empty())
                                                .or(choice.delta.reasoning_content.as_ref())
                                                .or(choice.delta.reasoning.as_ref())
                                                .or(choice.delta.thought.as_ref())
                                                .or(choice.delta.thinking.as_ref())
                                                .cloned()
                                                .unwrap_or_default();
                                            response.content = content;
                                        }
                                    }
                                    results.push(Ok(response));
                                }
                            }
                        }
                    }

                    if results.is_empty() {
                        Some((stream::iter(vec![]), (body, buffer)))
                    } else {
                        Some((stream::iter(results), (body, buffer)))
                    }
                }
                Err(e) => Some((
                    stream::iter(vec![Err(anyhow!("读取流失败: {}", e))]),
                    (body, buffer),
                )),
            }
        })
        .flatten();

        Ok(Box::pin(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use std::sync::Mutex;

    #[test]
    fn get_current_user_reads_display_name() {
        let user = SupabaseUser {
            id: "user-1".to_string(),
            email: Some("mail@example.com".to_string()),
            user_metadata: Some(serde_json::json!({
                "display_name": " Display ",
                "username": " legacy ",
                "avatar_url": " https://example.com/avatar.png "
            })),
            created_at: Some("2026-07-13T00:00:00Z".to_string()),
        };

        let mapped = user_info_from_supabase_user(user);

        assert_eq!(mapped.display_name.as_deref(), Some("Display"));
        assert_eq!(mapped.username.as_deref(), Some("legacy"));
        assert_eq!(
            mapped.avatar_url.as_deref(),
            Some("https://example.com/avatar.png")
        );
    }

    #[test]
    fn team_member_row_preserves_admin_role() {
        let row = TeamMemberRow {
            id: Some("member-1".to_string()),
            team_id: "team-1".to_string(),
            user_id: "user-1".to_string(),
            role: "admin".to_string(),
            joined_at: Some("2026-06-22T00:00:00Z".to_string()),
        };

        let member = TeamMember::from(row);

        assert_eq!(TeamRole::Admin, member.role);

        let row = TeamMemberRow::from(&member);
        assert_eq!("admin", row.role);
    }

    #[test]
    fn test_url_encode() {
        assert_eq!(SupabaseClient::url_encode("hello"), "hello");
        assert_eq!(SupabaseClient::url_encode("hello world"), "hello%20world");
        assert_eq!(SupabaseClient::url_encode("a+b=c"), "a%2Bb%3Dc");
    }

    #[tokio::test]
    async fn update_sync_data_uses_id_and_version_filter() {
        let http = Arc::new(RecordingHttpClient::respond_json(
            200,
            r#"[{"id":"cloud-1","owner_id":"user-1","team_id":null,"data_type":"connection","encrypted_data":"enc","key_version":1,"checksum":"b","version":8,"updated_at":"2026-07-03T00:00:00Z","deleted_at":null}]"#,
        ));
        let client = SupabaseClient::new(test_config(), http.clone());
        client.set_auth(
            "access".to_string(),
            "refresh".to_string(),
            "user-1".to_string(),
        );

        let mut data = test_cloud_sync_data();
        data.id = "cloud-1".to_string();
        data.version = 7;
        data.checksum = "b".to_string();
        let updated = client
            .update_sync_data(&data)
            .await
            .expect("update succeeds");
        let url = http.last_url();

        assert_eq!(8, updated.version);
        assert!(url.contains("id=eq.cloud-1"));
        assert!(url.contains("version=eq.7"));
    }

    #[test]
    fn update_sync_data_payload_includes_team_assignment() {
        let mut data = test_cloud_sync_data();
        data.team_id = Some("team-1".to_string());

        let payload = SyncDataUpdatePayload::from(&data);
        let json = serde_json::to_value(payload).expect("payload serializes");

        assert_eq!(serde_json::json!("team-1"), json["team_id"]);
    }

    #[test]
    fn update_sync_data_payload_clears_team_assignment_with_null() {
        let data = test_cloud_sync_data();

        let payload = SyncDataUpdatePayload::from(&data);
        let json = serde_json::to_value(payload).expect("payload serializes");

        assert_eq!(serde_json::Value::Null, json["team_id"]);
    }

    #[tokio::test]
    async fn update_sync_data_empty_patch_response_is_conflict() {
        let http = Arc::new(RecordingHttpClient::respond_json(200, "[]"));
        let client = SupabaseClient::new(test_config(), http);
        client.set_auth(
            "access".to_string(),
            "refresh".to_string(),
            "user-1".to_string(),
        );

        let error = client
            .update_sync_data(&test_cloud_sync_data())
            .await
            .expect_err("empty response means version filter matched no rows");

        assert!(matches!(error, CloudApiError::Conflict(_)));
    }

    #[tokio::test]
    async fn update_sync_data_rejects_unchanged_team_assignment() {
        let http = Arc::new(RecordingHttpClient::respond_json(
            200,
            r#"[{"id":"cloud-1","owner_id":"user-1","team_id":null,"data_type":"connection","encrypted_data":"enc","key_version":1,"checksum":"a","version":8,"updated_at":"2026-07-03T00:00:00Z","deleted_at":null}]"#,
        ));
        let client = SupabaseClient::new(test_config(), http);
        client.set_auth(
            "access".to_string(),
            "refresh".to_string(),
            "user-1".to_string(),
        );
        let mut data = test_cloud_sync_data();
        data.team_id = Some("team-1".to_string());

        let error = client
            .update_sync_data(&data)
            .await
            .expect_err("unchanged team assignment must not be reported as success");

        assert!(matches!(error, CloudApiError::Conflict(_)));
    }

    #[tokio::test]
    async fn update_sync_data_accepts_changed_team_assignment() {
        let http = Arc::new(RecordingHttpClient::respond_json(
            200,
            r#"[{"id":"cloud-1","owner_id":"user-1","team_id":"team-1","data_type":"connection","encrypted_data":"enc","key_version":1,"checksum":"a","version":8,"updated_at":"2026-07-03T00:00:00Z","deleted_at":null}]"#,
        ));
        let client = SupabaseClient::new(test_config(), http);
        client.set_auth(
            "access".to_string(),
            "refresh".to_string(),
            "user-1".to_string(),
        );
        let mut data = test_cloud_sync_data();
        data.team_id = Some("team-1".to_string());

        let updated = client
            .update_sync_data(&data)
            .await
            .expect("changed team assignment succeeds");

        assert_eq!(Some("team-1".to_string()), updated.team_id);
    }

    #[tokio::test]
    async fn delete_sync_data_requires_exactly_one_returned_row() {
        let one = r#"[{"id":"cloud-1","owner_id":"user-1","team_id":null,"data_type":"connection","encrypted_data":"enc","key_version":1,"checksum":"a","version":7,"updated_at":"2026-07-03T00:00:00Z","deleted_at":"2026-07-12T00:00:00Z"}]"#;
        let (client, http) = delete_client(one);
        client.delete_sync_data("cloud-1").await.expect("one row");
        assert_eq!(
            Some("return=representation".to_string()),
            http.last_prefer()
        );

        let error = delete_client("[]")
            .0
            .delete_sync_data("cloud-1")
            .await
            .expect_err("zero rows must fail");
        assert!(matches!(error, CloudApiError::Conflict(_)));

        let two = format!("[{row},{row}]", row = &one[1..one.len() - 1]);
        let leaked: &'static str = Box::leak(two.into_boxed_str());
        let error = delete_client(leaked)
            .0
            .delete_sync_data("cloud-1")
            .await
            .expect_err("multiple rows must fail");
        assert!(matches!(error, CloudApiError::ParseError(_)));
    }

    #[test]
    fn team_rpc_payloads_use_backend_parameter_names() {
        let create = serde_json::to_value(CreateTeamWithOwnerPayload {
            p_name: "Platform",
            p_description: None,
        })
        .expect("create payload serializes");
        assert_eq!(
            serde_json::json!({"p_name": "Platform", "p_description": null}),
            create
        );

        let create_with_description = serde_json::to_value(CreateTeamWithOwnerPayload {
            p_name: "Platform",
            p_description: Some("平台组"),
        })
        .expect("create payload serializes");
        assert_eq!(
            serde_json::json!({"p_name": "Platform", "p_description": "平台组"}),
            create_with_description
        );

        let add = serde_json::to_value(AddTeamMemberByEmailPayload {
            p_team_id: "team-1",
            p_email: "member@example.com",
            p_role: TeamRole::Admin.as_str(),
        })
        .expect("add payload serializes");
        assert_eq!(
            serde_json::json!({"p_team_id": "team-1", "p_email": "member@example.com", "p_role": "admin"}),
            add
        );

        let list = serde_json::to_value(ListTeamMembersWithEmailPayload {
            p_team_id: "team-1",
        })
        .expect("list payload serializes");
        assert_eq!(serde_json::json!({"p_team_id": "team-1"}), list);

        // 改角色 / 移除成员只传成员 ID，团队 ID 不参与服务端校验
        let role = serde_json::to_value(UpdateTeamMemberRolePayload {
            p_member_id: "member-1",
            p_role: TeamRole::Owner.as_str(),
        })
        .expect("role payload serializes");
        assert_eq!(
            serde_json::json!({"p_member_id": "member-1", "p_role": "owner"}),
            role
        );

        let removed = serde_json::to_value(RemoveTeamMemberPayload {
            p_member_id: "member-1",
        })
        .expect("remove payload serializes");
        assert_eq!(serde_json::json!({"p_member_id": "member-1"}), removed);

        let profile = serde_json::to_value(TeamProfileUpdatePayload {
            name: "Renamed",
            description: None,
        })
        .expect("profile payload serializes");
        assert_eq!(
            serde_json::json!({"name": "Renamed", "description": null}),
            profile
        );
    }

    #[test]
    fn rpc_error_message_prefers_postgrest_message() {
        let body = r#"{"code":"P0001","message":"Member not found","details":null,"hint":null}"#;
        assert_eq!("Member not found", rpc_error_message(body));

        assert_eq!("服务端未返回错误详情", rpc_error_message(""));
        assert_eq!("plain body", rpc_error_message("plain body"));
    }

    #[tokio::test]
    async fn create_team_with_owner_returns_rpc_uuid() {
        let (client, http) = team_client(200, r#""0b7a5e88-1c1f-4d0a-9d20-1234567890ab""#);

        let team_id = client
            .create_team_with_owner("Platform", Some("平台组"))
            .await
            .expect("create succeeds");

        assert_eq!("0b7a5e88-1c1f-4d0a-9d20-1234567890ab", team_id);
        assert!(
            http.last_url()
                .ends_with("/rest/v1/rpc/create_team_with_owner")
        );
    }

    #[tokio::test]
    async fn create_team_with_owner_accepts_wrapped_rpc_uuid() {
        let (client, _http) = team_client(
            200,
            r#"[{"create_team_with_owner":"0b7a5e88-1c1f-4d0a-9d20-1234567890ab"}]"#,
        );

        let team_id = client
            .create_team_with_owner("Platform", None)
            .await
            .expect("wrapped response parses");

        assert_eq!("0b7a5e88-1c1f-4d0a-9d20-1234567890ab", team_id);
    }

    #[tokio::test]
    async fn create_team_with_owner_surfaces_rpc_message() {
        let (client, _http) = team_client(
            400,
            r#"{"code":"P0001","message":"Team name is required","details":null,"hint":null}"#,
        );

        let error = client
            .create_team_with_owner("", None)
            .await
            .expect_err("rpc rejection must fail");

        match error {
            CloudApiError::ServerError(message) => assert_eq!("Team name is required", message),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[tokio::test]
    async fn add_team_member_by_email_returns_member_id() {
        let (client, http) = team_client(200, r#""member-9""#);

        let member_id = client
            .add_team_member_by_email("team-1", "member@example.com", TeamRole::Member)
            .await
            .expect("add succeeds");

        assert_eq!("member-9", member_id);
        assert!(
            http.last_url()
                .ends_with("/rest/v1/rpc/add_team_member_by_email")
        );
    }

    #[tokio::test]
    async fn list_team_members_with_email_maps_rows() {
        let (client, http) = team_client(
            200,
            r#"[{"id":"member-1","user_id":"user-1","email":"owner@example.com","role":"owner","joined_at":"2026-07-01T00:00:00Z"},{"id":"member-2","user_id":"user-2","email":null,"role":"admin","joined_at":null}]"#,
        );

        let members = client
            .list_team_members_with_email("team-1")
            .await
            .expect("list succeeds");

        assert_eq!(2, members.len());
        assert_eq!("member-1", members[0].id);
        assert_eq!("team-1", members[0].team_id);
        assert_eq!("user-1", members[0].user_id);
        assert_eq!("owner@example.com", members[0].email);
        assert_eq!(TeamRole::Owner, members[0].role);
        assert!(members[0].joined_at > 0);

        // email 为空时给空串，joined_at 缺失时给 0，UI 无需再处理 Option
        assert_eq!("", members[1].email);
        assert_eq!(TeamRole::Admin, members[1].role);
        assert_eq!(0, members[1].joined_at);
        assert!(
            http.last_url()
                .ends_with("/rest/v1/rpc/list_team_members_with_email")
        );
    }

    #[tokio::test]
    async fn set_team_member_role_accepts_empty_void_response() {
        let (client, http) = team_client(204, "");

        client
            .set_team_member_role("team-1", "member-1", TeamRole::Admin)
            .await
            .expect("void rpc succeeds");

        assert!(
            http.last_url()
                .ends_with("/rest/v1/rpc/update_team_member_role")
        );
    }

    #[tokio::test]
    async fn set_team_member_role_surfaces_rpc_message() {
        let (client, _http) = team_client(
            400,
            r#"{"code":"P0001","message":"Only owners can assign owners","details":null,"hint":null}"#,
        );

        let error = client
            .set_team_member_role("team-1", "member-1", TeamRole::Owner)
            .await
            .expect_err("rpc rejection must fail");

        match error {
            CloudApiError::ServerError(message) => {
                assert_eq!("Only owners can assign owners", message);
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[tokio::test]
    async fn remove_team_member_accepts_empty_void_response() {
        let (client, http) = team_client(200, "");

        client
            .remove_team_member("team-1", "member-1")
            .await
            .expect("void rpc succeeds");

        assert!(http.last_url().ends_with("/rest/v1/rpc/remove_team_member"));
    }

    #[tokio::test]
    async fn remove_team_member_surfaces_rpc_message() {
        let (client, _http) = team_client(
            400,
            r#"{"code":"P0001","message":"Owners cannot be removed from the website console","details":null,"hint":null}"#,
        );

        let error = client
            .remove_team_member("team-1", "owner-member")
            .await
            .expect_err("owner removal must fail");

        match error {
            CloudApiError::ServerError(message) => {
                assert_eq!("Owners cannot be removed from the website console", message)
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[tokio::test]
    async fn leave_team_deletes_current_users_membership() {
        let (client, http) = team_client(200, r#"[{"id":"member-1"}]"#);

        client.leave_team("team-1").await.expect("member can leave");

        let url = http.last_url();
        assert!(url.contains("/rest/v1/team_members?"));
        assert!(url.contains("team_id=eq.team-1"));
        assert!(url.contains("user_id=eq.user-1"));
        assert_eq!(
            Some("return=representation".to_string()),
            http.last_prefer()
        );
    }

    #[tokio::test]
    async fn leave_team_rejects_empty_delete_response() {
        let (client, _http) = team_client(200, "[]");

        let error = client
            .leave_team("team-1")
            .await
            .expect_err("RLS must not report a zero-row delete as success");

        assert!(matches!(error, CloudApiError::Conflict(_)));
    }

    #[tokio::test]
    async fn leave_team_surfaces_server_error() {
        let (client, _http) = team_client(
            403,
            r#"{"code":"42501","message":"new row violates row-level security policy","details":null,"hint":null}"#,
        );

        let error = client
            .leave_team("team-1")
            .await
            .expect_err("owner leave must fail");

        match error {
            CloudApiError::ServerError(message) => {
                assert_eq!("new row violates row-level security policy", message);
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[tokio::test]
    async fn update_team_profile_returns_updated_team() {
        let (client, http) = team_client(
            200,
            r#"[{"id":"team-1","name":"Renamed","owner_id":"user-1","description":"新说明","key_version":3,"created_at":"2026-07-01T00:00:00Z","updated_at":"2026-07-02T00:00:00Z"}]"#,
        );

        let team = client
            .update_team_profile("team-1", "Renamed", Some("新说明"))
            .await
            .expect("profile update succeeds");

        assert_eq!("team-1", team.id);
        assert_eq!("Renamed", team.name);
        assert_eq!(Some("新说明".to_string()), team.description);
        assert_eq!(3, team.key_version);
        assert_eq!(
            Some("return=representation".to_string()),
            http.last_prefer()
        );
        assert!(http.last_url().contains("/rest/v1/teams?id=eq.team-1"));
    }

    #[tokio::test]
    async fn update_team_profile_empty_patch_response_is_conflict() {
        // RLS 只放行 owner，越权时返回空数组而不是错误
        let (client, _http) = team_client(200, "[]");

        let error = client
            .update_team_profile("team-1", "Renamed", None)
            .await
            .expect_err("non-owner must not be reported as success");

        assert!(matches!(error, CloudApiError::Conflict(_)));
    }

    #[tokio::test]
    async fn update_team_profile_patch_conflict_is_reported() {
        let (client, _http) = team_client(409, r#"{"code":"23505"}"#);

        let error = client
            .update_team_profile("team-1", "Renamed", None)
            .await
            .expect_err("patch conflict must fail");

        assert!(matches!(error, CloudApiError::Conflict(_)));
    }

    struct RecordingHttpClient {
        status: u16,
        body: &'static str,
        last_url: Mutex<Option<String>>,
        last_prefer: Mutex<Option<String>>,
    }

    impl RecordingHttpClient {
        fn respond_json(status: u16, body: &'static str) -> Self {
            Self {
                status,
                body,
                last_url: Mutex::new(None),
                last_prefer: Mutex::new(None),
            }
        }

        fn last_url(&self) -> String {
            self.last_url
                .lock()
                .expect("last_url lock")
                .clone()
                .expect("request captured")
        }

        fn last_prefer(&self) -> Option<String> {
            self.last_prefer.lock().expect("prefer lock").clone()
        }
    }

    impl HttpClient for RecordingHttpClient {
        fn user_agent(&self) -> Option<&gpui::http_client::http::HeaderValue> {
            None
        }

        fn send(
            &self,
            req: Request<AsyncBody>,
        ) -> futures::future::BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            *self.last_url.lock().expect("last_url lock") = Some(req.uri().to_string());
            *self.last_prefer.lock().expect("prefer lock") = req
                .headers()
                .get("Prefer")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            let response = Response::builder()
                .status(self.status)
                .body(AsyncBody::from(self.body.as_bytes().to_vec()))
                .map_err(|error| anyhow!("build response failed: {error}"));
            async move { response }.boxed()
        }

        fn proxy(&self) -> Option<&gpui::http_client::Url> {
            None
        }
    }

    fn test_config() -> SupabaseConfig {
        SupabaseConfig {
            project_url: "https://project.supabase.co".to_string(),
            api_key: "anon".to_string(),
        }
    }

    fn delete_client(body: &'static str) -> (SupabaseClient, Arc<RecordingHttpClient>) {
        let http = Arc::new(RecordingHttpClient::respond_json(200, body));
        let client = SupabaseClient::new(test_config(), http.clone());
        client.set_auth(
            "access".to_string(),
            "refresh".to_string(),
            "user-1".to_string(),
        );
        (client, http)
    }

    fn team_client(status: u16, body: &'static str) -> (SupabaseClient, Arc<RecordingHttpClient>) {
        let http = Arc::new(RecordingHttpClient::respond_json(status, body));
        let client = SupabaseClient::new(test_config(), http.clone());
        client.set_auth(
            "access".to_string(),
            "refresh".to_string(),
            "user-1".to_string(),
        );
        (client, http)
    }

    fn test_cloud_sync_data() -> CloudSyncData {
        CloudSyncData {
            id: "cloud-1".to_string(),
            owner_id: "user-1".to_string(),
            team_id: None,
            data_type: data_type::CONNECTION.to_string(),
            encrypted_data: "enc".to_string(),
            key_version: 1,
            checksum: "a".to_string(),
            version: 7,
            updated_at: 1_000,
            deleted_at: None,
        }
    }
}
