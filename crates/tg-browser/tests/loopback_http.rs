//! Regression coverage for the loopback HTTP fixtures shared by Chrome tests.
#[path = "support/loopback.rs"]
mod loopback;

use std::error::Error;
use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

type TestResult = Result<(), Box<dyn Error + Send + Sync>>;

#[tokio::test]
async fn a_speculative_socket_does_not_hold_up_a_request_or_fixture_shutdown() -> TestResult {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let (stop, shutdown) = oneshot::channel();
    let (signal, mut ready) = mpsc::channel(2);
    let task = tokio::spawn(loopback::serve(listener, shutdown, move |mut client| {
        let signal = signal.clone();
        async move {
            signal.send(()).await?;
            let value = client.read_u8().await?;
            client.write_u8(value).await?;
            Ok(())
        }
    }));
    timeout(Duration::from_secs(5), async move {
        let mut idle = TcpStream::connect(address).await?;
        ready
            .recv()
            .await
            .ok_or("server did not accept the idle socket")?;
        let mut next = TcpStream::connect(address).await?;
        next.write_u8(73).await?;
        assert_eq!(next.read_u8().await?, 73);
        stop.send(()).map_err(|_| "server stopped early")?;
        task.await??;
        let mut byte = [0];
        assert_eq!(idle.read(&mut byte).await?, 0);
        TestResult::Ok(())
    })
    .await?
}

#[tokio::test]
async fn handler_failures_are_reported_to_the_fixture_owner() -> TestResult {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let task = tokio::spawn(loopback::serve(
        listener,
        std::future::pending::<()>(),
        |_| async { Err("failed HTTP handler".into()) },
    ));
    let _stream = TcpStream::connect(address).await?;
    let failure = timeout(Duration::from_secs(5), task)
        .await??
        .err()
        .ok_or("unexpected success")?;
    assert_eq!(failure.to_string(), "failed HTTP handler");
    Ok(())
}
