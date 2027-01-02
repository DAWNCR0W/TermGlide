//! Chrome can open speculative HTTP connections that send no headers. Each
//! connection has its own handler so an idle socket cannot block a real GET.
use std::error::Error;
use std::future::Future;

use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::net::{TcpListener, TcpStream};

const MAX_ACTIVE: usize = 16;

type Result = std::result::Result<(), Box<dyn Error + Send + Sync>>;

pub async fn serve<S, H, F>(listener: TcpListener, shutdown: S, handle: H) -> Result
where
    S: Future,
    H: Fn(TcpStream) -> F,
    F: Future<Output = Result>,
{
    tokio::pin!(shutdown);
    let mut handlers = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            // Drop all handlers together, closing idle connections. No per-client
            // tasks can outlive the fixture's listener or leak into another test.
            _ = &mut shutdown => return Ok(()),
            Some(result) = handlers.next(), if !handlers.is_empty() => result?,
            connection = listener.accept(), if handlers.len()<MAX_ACTIVE => {
                handlers.push(handle(connection?.0));
            }
        }
    }
}
