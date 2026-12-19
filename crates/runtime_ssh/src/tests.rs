use super::*;
use ssh::PtyConfig;
use std::collections::VecDeque;

#[derive(Default)]
struct Channel {
    events: VecDeque<ChannelEvent>,
    closed_stdin: bool,
}

#[async_trait::async_trait]
impl SshChannel for Channel {
    async fn exec(&mut self, command: &str) -> Result<()> {
        assert_eq!(command, "test");
        Ok(())
    }
    async fn eof(&mut self) -> Result<()> {
        self.closed_stdin = true;
        Ok(())
    }
    async fn recv(&mut self) -> Option<ChannelEvent> {
        assert!(self.closed_stdin);
        self.events.pop_front()
    }
    async fn close(&mut self) -> Result<()> {
        Ok(())
    }
    async fn request_shell(&mut self) -> Result<()> {
        unreachable!()
    }
    async fn request_pty(&mut self, _: &PtyConfig) -> Result<()> {
        unreachable!()
    }
    async fn set_env(&mut self, _: &str, _: &str) -> Result<()> {
        unreachable!()
    }
    async fn send_data(&mut self, _: &[u8]) -> Result<()> {
        unreachable!()
    }
    async fn resize_pty(&mut self, _: u32, _: u32) -> Result<()> {
        unreachable!()
    }
}

#[tokio::test]
async fn eof_does_not_hide_exit_status() {
    let mut channel = Channel::default();
    channel.events.extend([
        ChannelEvent::Data(b"out".to_vec()),
        ChannelEvent::ExtendedData {
            ext: 1,
            data: b"err".to_vec(),
        },
        ChannelEvent::Eof,
        ChannelEvent::ExitStatus(7),
        ChannelEvent::Close,
    ]);
    let output = collect(&mut channel, "test", 6, None)
        .await
        .unwrap()
        .structured_content;
    assert_eq!(output["exit_code"], 7);
    assert_eq!(output["stdout"], "out");
    assert_eq!(output["stderr"], "err");
}

#[tokio::test]
async fn missing_exit_status_and_oversized_output_fail() {
    let mut channel = Channel::default();
    assert!(collect(&mut channel, "test", 2, None).await.is_err());
    channel
        .events
        .extend([ChannelEvent::Data(vec![0; 3]), ChannelEvent::ExitStatus(0)]);
    assert!(collect(&mut channel, "test", 2, None).await.is_err());
}
