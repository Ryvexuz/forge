//! Who a server is, and that nobody listens in.
//!
//! A server has an Ed25519 key pair and shows the public half as a raw public key (RFC 7250), so
//! there are no certificates and no authorities. Players who got the public key with the address
//! know that they reached that server. Without it the connection is encrypted all the same, but
//! somebody in the middle could pretend to be the server.

use std::str::FromStr;
use std::sync::Arc;

use quinn_proto::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature_with_raw_key};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer,
    UnixTime,
};
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::sign::CertifiedKey;
use rustls::version::TLS13;
use rustls::{CertificateError, DigitallySignedStruct, Error, PeerIncompatible, SignatureScheme};

/// Both sides name the protocol, so that other programs on the same port are turned away.
const PROTOCOL: &[u8] = b"forge-game/1";

/// What stands before the 32 bytes of an Ed25519 key in its standard form (RFC 8410).
const SPKI_HEAD: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// Tells one server from another. Written as 64 hexadecimal digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PublicKey(pub [u8; 32]);

impl std::fmt::Display for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FromStr for PublicKey {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let wrong = || "a server key has 64 hexadecimal digits".to_owned();
        if text.len() != 64 || !text.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(wrong());
        }
        let mut key = [0; 32];
        for (index, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).map_err(|_| wrong())?;
        }
        Ok(Self(key))
    }
}

impl PublicKey {
    fn to_spki(self) -> Vec<u8> {
        [&SPKI_HEAD[..], &self.0].concat()
    }

    pub(crate) fn from_spki(spki: &[u8]) -> Option<Self> {
        let key = spki.strip_prefix(&SPKI_HEAD)?;
        key.try_into().ok().map(Self)
    }
}

/// The secret half and the public half. Whoever has the secret half can pretend to be the server.
pub struct ServerKey {
    secret: Vec<u8>,
    public: PublicKey,
}

impl std::fmt::Debug for ServerKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ServerKey({})", self.public)
    }
}

impl ServerKey {
    pub fn generate() -> Result<Self, String> {
        let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new());
        let secret = secret.map_err(|_| "the system has no random numbers".to_owned())?;
        Self::from_secret(secret.as_ref())
    }

    /// Reads what [`Self::secret`] gave.
    pub fn from_secret(secret: &[u8]) -> Result<Self, String> {
        let pair = Ed25519KeyPair::from_pkcs8(secret).map_err(|_| "this is no server key")?;
        let public = pair.public_key().as_ref().try_into();
        Ok(Self {
            secret: secret.to_vec(),
            public: PublicKey(public.map_err(|_| "this is no server key")?),
        })
    }

    /// For a file that only the owner of the server can read.
    pub fn secret(&self) -> &[u8] {
        &self.secret
    }

    pub fn public(&self) -> PublicKey {
        self.public
    }
}

/// 32 bytes that nobody can guess.
pub fn random_secret() -> Result<[u8; 32], String> {
    let mut out = [0; 32];
    let filled = SystemRandom::new().fill(&mut out);
    filled.map_err(|_| "the system has no random numbers".to_owned())?;
    Ok(out)
}

/// Recorded traffic could be read one day by a quantum computer that breaks X25519. That does not
/// matter for games, and the alternative (aws-lc-rs) needs a C toolchain with an assembler.
#[expect(
    deprecated,
    reason = "only a hint that ring lacks post-quantum key exchange"
)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub(crate) fn server_config(key: &ServerKey) -> Result<quinn_proto::ServerConfig, String> {
    let provider = provider();
    let secret = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.secret.clone()));
    let signer = provider.key_provider.load_private_key(secret);
    let signer = signer.map_err(|e| e.to_string())?;
    let shown = CertificateDer::from(key.public.to_spki());
    let shown = Arc::new(CertifiedKey::new(vec![shown], signer));
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(shown)));
    tls.alpn_protocols = vec![PROTOCOL.to_vec()];
    // Nothing is resumed, so nothing has to be remembered.
    tls.send_tls13_tickets = 0;
    let crypto = QuicServerConfig::try_from(tls).map_err(|e| e.to_string())?;
    let mut config = quinn_proto::ServerConfig::with_crypto(Arc::new(crypto));
    let mut tokens = quinn_proto::ValidationTokenConfig::default();
    tokens.sent(0);
    config.validation_token_config(tokens);
    Ok(config)
}

pub(crate) fn client_config(
    expected: Option<PublicKey>,
) -> Result<quinn_proto::ClientConfig, String> {
    let provider = provider();
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&TLS13])
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(CheckKey { expected, provider }))
        .with_no_client_auth();
    tls.alpn_protocols = vec![PROTOCOL.to_vec()];
    tls.resumption = rustls::client::Resumption::disabled();
    let crypto = QuicClientConfig::try_from(tls).map_err(|e| e.to_string())?;
    Ok(quinn_proto::ClientConfig::new(Arc::new(crypto)))
}

/// Accepts one key, or any key if none is known. The signature is checked in both cases, so the
/// server has the secret half of the key that it shows.
#[derive(Debug)]
struct CheckKey {
    expected: Option<PublicKey>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for CheckKey {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let key = PublicKey::from_spki(end_entity).ok_or(CertificateError::BadEncoding)?;
        match self.expected {
            Some(expected) if expected != key => {
                Err(CertificateError::ApplicationVerificationFailure.into())
            }
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(PeerIncompatible::Tls12NotOffered.into())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature_with_raw_key(
            message,
            &SubjectPublicKeyInfoDer::from(cert.as_ref()),
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_survive_text_and_files() {
        let key = ServerKey::generate().unwrap();
        let text = key.public().to_string();
        assert_eq!(text.parse(), Ok(key.public()));
        let again = ServerKey::from_secret(key.secret()).unwrap();
        assert_eq!(again.public(), key.public());
        assert!(!format!("{key:?}").contains(&format!("{:?}", key.secret())));
        assert!(ServerKey::from_secret(b"no key").is_err());
        assert!("12".parse::<PublicKey>().is_err());
        assert!("zz".repeat(32).parse::<PublicKey>().is_err());
    }
}
