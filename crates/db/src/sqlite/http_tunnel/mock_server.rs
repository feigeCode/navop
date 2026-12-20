use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub(crate) struct CapturedRequest {
    pub(crate) head: String,
    pub(crate) body: Vec<u8>,
}

pub(crate) struct MockResponse {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
    pub(crate) include_content_length: bool,
    pub(crate) extra_headers: Vec<(String, String)>,
}

impl MockResponse {
    pub(crate) fn ok(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            body,
            include_content_length: true,
            extra_headers: Vec::new(),
        }
    }
}

pub(crate) struct MockServer {
    pub(crate) url: String,
    requests: mpsc::UnboundedReceiver<CapturedRequest>,
    worker: JoinHandle<()>,
}

impl MockServer {
    pub(crate) async fn finish(mut self) -> CapturedRequest {
        let request = self.next_request().await;
        self.worker.await.expect("mock server should finish");
        request
    }

    pub(crate) async fn next_request(&mut self) -> CapturedRequest {
        self.requests
            .recv()
            .await
            .expect("request should be captured")
    }

    pub(crate) async fn shutdown(self) {
        self.worker.await.expect("mock server should finish");
    }
}

pub(crate) async fn spawn_server(response: MockResponse) -> MockServer {
    spawn_servers(vec![response], None).await
}

pub(crate) async fn spawn_server_inner(
    response: MockResponse,
    response_gate: Option<oneshot::Receiver<()>>,
) -> MockServer {
    spawn_servers(vec![response], response_gate).await
}

pub(crate) async fn spawn_server_sequence(responses: Vec<MockResponse>) -> MockServer {
    spawn_servers(responses, None).await
}

async fn spawn_servers(
    responses: Vec<MockResponse>,
    response_gate: Option<oneshot::Receiver<()>>,
) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (request_tx, requests) = mpsc::unbounded_channel();
    let worker = tokio::spawn(async move {
        let mut response_gate = response_gate;
        for response in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let captured = read_request(&mut stream).await;
            let _ = request_tx.send(captured);
            if let Some(gate) = response_gate.take() {
                let _ = gate.await;
            }
            write_response(&mut stream, response).await;
        }
    });
    MockServer {
        url: format!("http://{address}/ntunnel_sqlite.php"),
        requests,
        worker,
    }
}

async fn read_request(stream: &mut TcpStream) -> CapturedRequest {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 4096];
    let (header_end, content_length) = loop {
        let count = stream.read(&mut buffer).await.unwrap();
        assert!(count > 0, "request headers should arrive");
        bytes.extend_from_slice(&buffer[..count]);
        if let Some(offset) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&bytes[..offset + 4]).into_owned();
            let content_length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            break (offset + 4, content_length);
        }
    };
    while bytes.len() < header_end + content_length {
        let count = stream.read(&mut buffer).await.unwrap();
        assert!(count > 0, "request body should arrive");
        bytes.extend_from_slice(&buffer[..count]);
    }
    CapturedRequest {
        head: String::from_utf8_lossy(&bytes[..header_end]).into_owned(),
        body: bytes[header_end..header_end + content_length].to_vec(),
    }
}

async fn write_response(stream: &mut TcpStream, response: MockResponse) {
    let mut head = format!("HTTP/1.1 {} Mock\r\nConnection: close\r\n", response.status);
    if response.include_content_length {
        head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
    }
    for (name, value) in response.extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("Content-Type: text/plain\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&response.body).await;
    let _ = stream.shutdown().await;
}
