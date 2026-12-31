//! Concrete transports that carry the framed protocol.
//!
//! Two are provided:
//! * [`tcp`] — a plain TCP transport used for LAN/direct connections and for the
//!   integration tests (real OS network stack, loopback).
//! * [`quic`] — a QUIC transport built on **quinn** (the same QUIC stack that
//!   `iroh` builds on). See the developer manual for why quinn was chosen over
//!   wiring the full iroh endpoint for this milestone, and how iroh's relay /
//!   NAT-traversal endpoint can be layered in later without touching the
//!   protocol or session code (both are transport-agnostic).
//!
//! Application-layer mutual authentication (Ed25519 challenge/response in
//! [`crate::session`]) is what actually authenticates peers, so the QUIC TLS
//! layer uses a self-signed certificate purely to establish the encrypted
//! channel; peer identity is pinned at the app layer, not via a CA.

pub mod tcp {
    use crate::session::{serve_connection, HostContext};
    use std::sync::Arc;
    use tokio::net::{TcpListener, TcpStream};

    /// Bind a TCP listener and serve inbound connections until `shutdown` fires.
    pub async fn serve(
        listener: TcpListener,
        ctx: Arc<HostContext>,
    ) -> std::io::Result<()> {
        loop {
            let (stream, _peer) = listener.accept().await?;
            let ctx = ctx.clone();
            tokio::spawn(async move {
                let _ = serve_connection(stream, ctx).await;
            });
        }
    }

    /// Connect to a host over TCP, returning the raw stream for `Client::connect`.
    pub async fn connect(addr: &str) -> std::io::Result<TcpStream> {
        TcpStream::connect(addr).await
    }
}

pub mod quic {
    use quinn::crypto::rustls::QuicClientConfig;
    use quinn::{ClientConfig, Endpoint, ServerConfig};
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    /// A quinn bidirectional stream presented as a single AsyncRead + AsyncWrite
    /// duplex so it can drive the transport-agnostic session code directly.
    pub struct BiStream {
        pub send: quinn::SendStream,
        pub recv: quinn::RecvStream,
        /// Kept alive so the underlying QUIC connection is not closed while the
        /// stream is in use (dropping the Connection tears down its streams).
        _conn: quinn::Connection,
    }

    impl AsyncRead for BiStream {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            <quinn::RecvStream as AsyncRead>::poll_read(std::pin::Pin::new(&mut self.recv), cx, buf)
        }
    }

    impl AsyncWrite for BiStream {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            <quinn::SendStream as AsyncWrite>::poll_write(std::pin::Pin::new(&mut self.send), cx, buf)
        }
        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            <quinn::SendStream as AsyncWrite>::poll_flush(std::pin::Pin::new(&mut self.send), cx)
        }
        fn poll_shutdown(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            <quinn::SendStream as AsyncWrite>::poll_shutdown(std::pin::Pin::new(&mut self.send), cx)
        }
    }

    /// Certificate verifier that accepts any server certificate. Safe here only
    /// because peer identity is verified at the application layer via Ed25519.
    #[derive(Debug)]
    struct SkipServerVerification(Arc<rustls::crypto::CryptoProvider>);

    impl rustls::client::danger::ServerCertVerifier for SkipServerVerification {
        fn verify_server_cert(
            &self,
            _end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &rustls::pki_types::CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &rustls::pki_types::CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    #[allow(deprecated)]
    fn provider() -> Arc<rustls::crypto::CryptoProvider> {
        Arc::new(rustls::crypto::ring::default_provider())
    }

    /// Build a server endpoint bound to `addr` with a fresh self-signed cert.
    pub fn server_endpoint(addr: SocketAddr) -> anyhow::Result<Endpoint> {
        let cert = rcgen::generate_simple_self_signed(vec!["janus".to_string()])?;
        let cert_der = rustls::pki_types::CertificateDer::from(cert.cert.der().to_vec());
        let key_der = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());

        let mut server_crypto = rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der.into())?;
        server_crypto.alpn_protocols = vec![b"janus/1".to_vec()];

        let server_config = ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto)?,
        ));
        let endpoint = Endpoint::server(server_config, addr)?;
        Ok(endpoint)
    }

    /// Build a client endpoint (ephemeral local port) that accepts any server cert.
    pub fn client_endpoint() -> anyhow::Result<Endpoint> {
        let mut client_crypto = rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(SkipServerVerification(provider())))
            .with_no_client_auth();
        client_crypto.alpn_protocols = vec![b"janus/1".to_vec()];

        let client_config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(client_crypto)?));
        let mut endpoint = Endpoint::client("0.0.0.0:0".parse()?)?;
        endpoint.set_default_client_config(client_config);
        Ok(endpoint)
    }

    /// Accept the next incoming connection and its first bi-stream.
    pub async fn accept_bi(endpoint: &Endpoint) -> anyhow::Result<BiStream> {
        let incoming = endpoint.accept().await.ok_or_else(|| anyhow::anyhow!("endpoint closed"))?;
        let conn = incoming.await?;
        let (send, recv) = conn.accept_bi().await?;
        Ok(BiStream { send, recv, _conn: conn })
    }

    /// Connect to `addr` and open a bi-stream.
    pub async fn connect_bi(endpoint: &Endpoint, addr: SocketAddr) -> anyhow::Result<BiStream> {
        let conn = endpoint.connect(addr, "janus")?.await?;
        let (mut send, recv) = conn.open_bi().await?;
        // Nudge the stream open so the server's accept_bi resolves even before the
        // first protocol frame is written by the caller.
        use tokio::io::AsyncWriteExt;
        send.flush().await.ok();
        Ok(BiStream { send, recv, _conn: conn })
    }
}
