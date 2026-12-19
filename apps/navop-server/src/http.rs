//! Authenticated Streamable HTTP MCP transport. Default bind is loopback.
use anyhow::Result;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use public_mcp::protocol::PublicMcpServer;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::convert::Infallible;
use std::{net::SocketAddr, sync::Arc};
use tokio_util::sync::CancellationToken;
use tower::Service;

pub async fn serve(protocol: PublicMcpServer, bind: SocketAddr, token: String) -> Result<()> {
    let cancellation = CancellationToken::new();
    let config = StreamableHttpServerConfig::default()
        .with_json_response(true)
        .with_cancellation_token(cancellation.child_token());
    let manager = Arc::new(LocalSessionManager::default());
    let make = protocol.clone();
    type Body = http_body_util::combinators::BoxBody<hyper::body::Bytes, Infallible>;
    let inner = StreamableHttpService::new(move || Ok(make.clone()), manager, config);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    println!("MCP HTTP listening on http://{addr}/mcp");
    let token = Arc::new(token);
    let service = tower::service_fn(move |request: hyper::Request<Incoming>| {
        let mut inner = inner.clone();
        let token = token.clone();
        async move {
            let result: Result<http::Response<Body>, Infallible> = async {
                let allowed = request
                    .headers()
                    .get(http::header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .is_some_and(|value| constant_time_eq(value, &token));
                if !allowed || request.uri().path() != "/mcp" {
                    return Ok::<_, std::convert::Infallible>(
                        http::Response::builder()
                            .status(http::StatusCode::UNAUTHORIZED)
                            .body(String::new().boxed())
                            .expect("static response"),
                    );
                }
                inner
                    .call(request)
                    .await
                    .map(|response| response.map(|body| body.boxed()))
                    .map_err(|error| {
                        eprintln!("HTTP error: {error}");
                        match error {}
                    })
            }
            .await;
            result
        }
    });
    loop {
        let (stream, _) = tokio::select! {
            connection = listener.accept() => connection?,
            _ = cancellation.cancelled() => break,
            result = shutdown_signal() => { result?; break; },
        };
        let io = TokioIo::new(stream);
        let service = service.clone();
        tokio::spawn(async move {
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, TowerToHyperService::new(service))
                .await;
        });
    }
    cancellation.cancel();
    Ok(())
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut termination =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = termination.recv() => {},
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.bytes()
        .zip(right.bytes())
        .fold(0, |acc, (a, b)| acc | (a ^ b))
        == 0
}
