//! The local certificate authority and the leaf certificates it signs.
//!
//! Only the injected payload trusts this CA, and only inside Phoenix. As a second line of defence the
//! CA carries critical Name Constraints, so even a system that trusted it could not be shown a
//! certificate of ours for a name outside Discord's domains.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
    PKCS_ECDSA_P256_SHA256,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;
use time::{Duration, OffsetDateTime};

/// DNS subtrees the CA may sign for. A subtree covers every subdomain, so this also permits
/// `ptb.discord.com`, `canary.discord.com` and `cdn.discordapp.com`.
pub const PERMITTED_DOMAINS: [&str; 3] = ["discord.com", "discord.gg", "discordapp.com"];

const CA_NAME: &str = "pawcord local CA";
const CA_LIFETIME: Duration = Duration::days(3650);
const LEAF_LIFETIME: Duration = Duration::days(90);
/// Leaves are replaced this long before they expire.
const RENEW_BEFORE: Duration = Duration::days(7);

#[derive(Debug, thiserror::Error)]
pub enum CertError {
    #[error("certificate generation failed: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("{0} is not a Discord domain")]
    NotPermitted(String),
    #[error("the stored CA certificate and private key do not belong together")]
    KeyMismatch,
    #[error("the leaf key was refused: {0}")]
    LeafKey(#[from] rustls::Error),
}

/// Signs and caches leaf certificates.
pub struct CertAuthority {
    der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
    leaves: Mutex<HashMap<String, Leaf>>,
}

struct Leaf {
    key: Arc<CertifiedKey>,
    renew_at: OffsetDateTime,
}

impl CertAuthority {
    pub fn generate() -> Result<Self, CertError> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let der = ca_params().self_signed(&key)?.der().clone();
        Ok(Self::assemble(der, key))
    }

    /// Restores a CA from what [`Self::certificate_der`] and [`Self::private_key_der`] returned.
    pub fn load(certificate: Vec<u8>, private_key: &[u8]) -> Result<Self, CertError> {
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key));
        let key = KeyPair::from_der_and_sign_algo(&key, &PKCS_ECDSA_P256_SHA256)?;
        let public = key.public_key_raw();
        if !certificate.windows(public.len()).any(|part| part == public) {
            return Err(CertError::KeyMismatch);
        }
        Ok(Self::assemble(certificate.into(), key))
    }

    fn assemble(der: CertificateDer<'static>, key: KeyPair) -> Self {
        // The issuer name and key identifier follow from constants and the key, so the stored
        // certificate never needs to be parsed.
        Self {
            der,
            issuer: Issuer::new(ca_params(), key),
            leaves: Mutex::default(),
        }
    }

    pub fn certificate_der(&self) -> &CertificateDer<'static> {
        &self.der
    }

    /// PKCS#8. The caller is responsible for encrypting it before it reaches a disk.
    pub fn private_key_der(&self) -> &[u8] {
        self.issuer.key().serialized_der()
    }

    /// A certificate for exactly `host`, from the cache if a current one is there.
    pub fn leaf(&self, host: &str) -> Result<Arc<CertifiedKey>, CertError> {
        let host = host.to_ascii_lowercase();
        if !is_permitted(&host) {
            return Err(CertError::NotPermitted(host));
        }
        let now = OffsetDateTime::now_utc();
        let mut leaves = self
            .leaves
            .lock()
            .unwrap_or_else(|broken| broken.into_inner());
        if let Some(leaf) = leaves.get(&host).filter(|leaf| now < leaf.renew_at) {
            return Ok(leaf.key.clone());
        }
        let key = Arc::new(self.issue(&host, now - Duration::days(1), now + LEAF_LIFETIME)?);
        let renew_at = now + LEAF_LIFETIME - RENEW_BEFORE;
        leaves.insert(
            host,
            Leaf {
                key: key.clone(),
                renew_at,
            },
        );
        Ok(key)
    }

    /// Signs without the domain check or the cache. Public so that tests elsewhere can make the
    /// certificates that must be refused.
    #[doc(hidden)]
    pub fn issue(
        &self,
        host: &str,
        not_before: OffsetDateTime,
        not_after: OffsetDateTime,
    ) -> Result<CertifiedKey, CertError> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = CertificateParams::new(vec![host.to_owned()])?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, host);
        params.not_before = not_before;
        params.not_after = not_after;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let leaf = params.signed_by(&key, &self.issuer)?;
        let signer = rustls::crypto::aws_lc_rs::sign::any_ecdsa_type(&PrivateKeyDer::Pkcs8(
            PrivatePkcs8KeyDer::from(key.serialize_der()),
        ))?;
        // The CA is sent too, so Windows sees the whole chain and applies the Name Constraints.
        Ok(CertifiedKey::new(
            vec![leaf.der().clone(), self.der.clone()],
            signer,
        ))
    }
}

/// The cryptography every TLS connection of ours uses, the same library as Phoenix's own.
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn is_permitted(host: &str) -> bool {
    PERMITTED_DOMAINS.iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

fn ca_params() -> CertificateParams {
    let now = OffsetDateTime::now_utc();
    let mut params = CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, CA_NAME);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.not_before = now - Duration::days(1);
    params.not_after = now + CA_LIFETIME;
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: PERMITTED_DOMAINS
            .iter()
            .map(|domain| GeneralSubtree::DnsName((*domain).to_owned()))
            .collect(),
        // Permitting DNS names says nothing about IP addresses, so those are excluded outright.
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::V4([0; 4], [0; 4])),
            GeneralSubtree::IpAddress(CidrSubnet::V6([0; 16], [0; 16])),
        ],
    });
    params
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::WebPkiServerVerifier;
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{ServerName, UnixTime};

    fn verify(
        trusted: &CertAuthority,
        leaf: &CertifiedKey,
        host: &str,
    ) -> Result<(), rustls::Error> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(trusted.certificate_der().clone()).unwrap();
        let provider = crypto_provider();
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .unwrap();
        let name = ServerName::try_from(host.to_owned()).unwrap();
        verifier
            .verify_server_cert(&leaf.cert[0], &leaf.cert[1..], &name, &[], UnixTime::now())
            .map(drop)
    }

    fn unchecked(ca: &CertAuthority, host: &str) -> CertifiedKey {
        let now = OffsetDateTime::now_utc();
        ca.issue(host, now - Duration::days(1), now + Duration::days(1))
            .unwrap()
    }

    #[test]
    fn leaves_verify_for_their_own_host_only() {
        let ca = CertAuthority::generate().unwrap();
        for host in [
            "discord.com",
            "canary.discord.com",
            "gateway.discord.gg",
            "cdn.discordapp.com",
        ] {
            verify(&ca, &ca.leaf(host).unwrap(), host).unwrap();
        }
        assert!(verify(&ca, &ca.leaf("discord.com").unwrap(), "ptb.discord.com").is_err());
    }

    #[test]
    fn other_domains_are_refused_by_us_and_by_the_constraints() {
        let ca = CertAuthority::generate().unwrap();
        for host in ["example.com", "notdiscord.com", "discord.com.example.com"] {
            assert!(matches!(ca.leaf(host), Err(CertError::NotPermitted(_))));
            assert!(verify(&ca, &unchecked(&ca, host), host).is_err());
        }
        assert!(verify(&ca, &unchecked(&ca, "127.0.0.1"), "127.0.0.1").is_err());
    }

    #[test]
    fn a_reloaded_ca_signs_for_the_same_root() {
        let ca = CertAuthority::generate().unwrap();
        let again =
            CertAuthority::load(ca.certificate_der().to_vec(), ca.private_key_der()).unwrap();
        verify(&ca, &again.leaf("discord.com").unwrap(), "discord.com").unwrap();
        let other = CertAuthority::generate().unwrap();
        assert!(matches!(
            CertAuthority::load(ca.certificate_der().to_vec(), other.private_key_der()),
            Err(CertError::KeyMismatch)
        ));
    }

    #[test]
    fn leaves_are_cached() {
        let ca = CertAuthority::generate().unwrap();
        assert!(Arc::ptr_eq(
            &ca.leaf("discord.com").unwrap(),
            &ca.leaf("DISCORD.com").unwrap()
        ));
    }
}
