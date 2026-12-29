//! gRPC client over the engine's Unix socket.

use std::path::{Path, PathBuf};

use crate::engine_client::EngineClient;
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

/// Connects to the engine socket. Fails fast when there is no socket or nobody is listening.
/// The decode limit is raised (T12.1): replayed events now carry full agent
/// prompts, and a long run's recent list can exceed tonic's default 4 MB. The
/// socket is local and the engine is the only source, so the limit is safe to
/// lift.
pub async fn connect(socket: &Path) -> Result<EngineClient<Channel>, tonic::transport::Error> {
    let socket: PathBuf = socket.to_path_buf();
    // The URI is required by the API but never used: the connector dials the socket.
    let channel = Endpoint::try_from("http://engine.invalid")?
        .connect_with_connector(service_fn(move |_: Uri| {
            let socket = socket.clone();
            async move { Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(socket).await?)) }
        }))
        .await?;
    Ok(EngineClient::new(channel).max_decoding_message_size(usize::MAX))
}
