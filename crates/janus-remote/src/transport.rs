//! The network transport: QUIC (always encrypted) built on `quinn`.
//!
//! The TLS certificate is self-signed and only sets up the encrypted channel.
//! Peers are authenticated in [`crate::session`] with Ed25519 signatures that
//! also cover [`quic::BiStream::binding`], a value unique to this exact TLS
//! session, so a machine in the middle cannot relay a login.

pub mod quic {
    use crate::session::{serve_connection, HostContext};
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

    impl BiStream {
        /// Keying material unique to this TLS session (RFC 5705 exporter).
        pub fn binding(&self) -> anyhow::Result<[u8; 32]> {
            let mut out = [0u8; 32];
            self._conn
                .export_keying_material(&mut out, b"janus channel binding", b"")
                .map_err(|_| anyhow::anyhow!("cannot derive channel binding"))?;
            Ok(out)
        }
    }

    fn transport_config() -> Arc<quinn::TransportConfig> {
        let mut t = quinn::TransportConfig::default();
        t.keep_alive_interval(Some(std::time::Duration::from_secs(5)));
        t.max_idle_timeout(Some(std::time::Duration::from_secs(30).try_into().unwrap()));
        t.stream_receive_window((16u32 << 20).into());
        t.receive_window((64u32 << 20).into());
        t.send_window(64 << 20);
        t.max_concurrent_bidi_streams(160u32.into());
        Arc::new(t)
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
        server_crypto.alpn_protocols = vec![b"janus/2".to_vec()];

        let mut server_config = ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto)?,
        ));
        server_config.transport_config(transport_config());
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
        client_crypto.alpn_protocols = vec![b"janus/2".to_vec()];

        let mut client_config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(client_crypto)?));
        client_config.transport_config(transport_config());
        let mut endpoint = Endpoint::client("0.0.0.0:0".parse()?)?;
        endpoint.set_default_client_config(client_config);
        Ok(endpoint)
    }

    const MAX_CONNECTIONS: usize = 64;

    /// Serve connections until the endpoint is closed. Each connection may open
    /// several streams, which is how many files move at once.
    pub async fn serve(endpoint: Endpoint, ctx: Arc<HostContext>) {
        while let Some(incoming) = endpoint.accept().await {
            // Strangers cannot pile up connections on a host that runs for days.
            if endpoint.open_connections() > MAX_CONNECTIONS { incoming.refuse(); continue; }
            let ctx = ctx.clone();
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else { return };
                while let Ok((send, recv)) = conn.accept_bi().await {
                    let stream = BiStream { send, recv, _conn: conn.clone() };
                    let ctx = ctx.clone();
                    tokio::spawn(async move {
                        let Ok(binding) = stream.binding() else { return };
                        if let Err(e) = serve_connection(stream, binding, ctx).await {
                            tracing::debug!("session ended: {e}");
                        }
                    });
                }
            });
        }
    }

    pub async fn connect(endpoint: &Endpoint, addr: SocketAddr) -> anyhow::Result<quinn::Connection> {
        Ok(endpoint.connect(addr, "janus")?.await?)
    }

    pub async fn open(conn: &quinn::Connection) -> anyhow::Result<BiStream> {
        let (send, recv) = conn.open_bi().await?;
        Ok(BiStream { send, recv, _conn: conn.clone() })
    }
}
