//! The panel's certificate.
//!
//! Unless the user has one, muxel makes a small certificate authority for this
//! computer and signs its own certificates with it, so that a device which has
//! been told to trust the authority once keeps trusting the panel. Somebody who
//! steals the authority's key could pretend to be what it may sign for, so that
//! is only this computer's names and addresses of private networks, and only for
//! servers.

use crate::host;
use anyhow::{Context as _, Result};
use muxel_core::web::WebConfig;
use muxel_store::web as files;
use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, PKCS_ECDSA_P256_SHA256,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;
use time::{Duration, OffsetDateTime};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// Apple's systems take no certificate that is valid for longer than 398 days.
const CERTIFICATE_DAYS: i64 = 397;
const RENEW_BEFORE_DAYS: i64 = 30;
const AUTHORITY_DAYS: i64 = 3650;

/// The networks no outside address belongs to, with their prefix lengths.
const PRIVATE_NETWORKS: [(IpAddr, u8); 8] = [
    (IpAddr::V4(Ipv4Addr::new(127, 0, 0, 0)), 8),
    (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)), 8),
    (IpAddr::V4(Ipv4Addr::new(172, 16, 0, 0)), 12),
    (IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16),
    // Shared address space, which Tailscale uses.
    (IpAddr::V4(Ipv4Addr::new(100, 64, 0, 0)), 10),
    (IpAddr::V4(Ipv4Addr::new(169, 254, 0, 0)), 16),
    (IpAddr::V6(Ipv6Addr::LOCALHOST), 128),
    (IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0)), 7),
];

fn is_private(address: IpAddr) -> bool {
    PRIVATE_NETWORKS
        .iter()
        .any(|(network, prefix)| match (address, network) {
            (IpAddr::V4(ip), IpAddr::V4(net)) => {
                (ip.to_bits() ^ net.to_bits()).leading_zeros() >= u32::from(*prefix)
            }
            (IpAddr::V6(ip), IpAddr::V6(net)) => {
                (ip.to_bits() ^ net.to_bits()).leading_zeros() >= u32::from(*prefix)
            }
            _ => false,
        })
}

/// muxel's authority and the certificate it last signed.
#[derive(Serialize, Deserialize)]
struct Made {
    /// The authority's name, which its certificates have to repeat.
    authority_name: String,
    authority: String,
    authority_key: String,
    /// The names the authority may sign for.
    allowed: Vec<String>,
    authority_ends: i64,
    certificate: String,
    key: String,
    /// The names and addresses in the certificate.
    names: Vec<String>,
    ends: i64,
}

fn made_path() -> Result<PathBuf> {
    Ok(files::secrets_dir()
        .context("no data directory")?
        .join("certificates.json"))
}

fn load() -> Option<Made> {
    serde_json::from_slice(&std::fs::read(made_path().ok()?).ok()?).ok()
}

/// When [`made_path`] was last written, which tells whether it is another one.
pub(crate) fn made_at() -> Option<SystemTime> {
    std::fs::metadata(made_path().ok()?).ok()?.modified().ok()
}

/// Whether `name` is a whole top-level domain. An authority that may sign for a
/// computer's name may sign for everything under it, too, so it can't be made for a
/// computer called `dev`.
fn is_top_level(name: &str) -> bool {
    // From https://data.iana.org/TLD/tlds-alpha-by-domain.txt
    include_str!("top-level-domains.txt")
        .lines()
        .any(|domain| domain.eq_ignore_ascii_case(name))
}

/// The names and addresses the certificate should have now.
fn wanted(config: &WebConfig) -> (Vec<String>, Vec<String>) {
    let names = host::names(&config.hostnames)
        .into_iter()
        .filter(|name| name.parse::<IpAddr>().is_err() && !is_top_level(name))
        .collect();
    let mut addresses = vec![
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];
    addresses.extend(host::addresses());
    addresses.extend(config.address().filter(|address| !address.is_unspecified()));
    // One address the authority may not sign for spoils the whole certificate.
    addresses.retain(|address| is_private(*address));
    addresses.sort();
    addresses.dedup();
    (names, addresses.iter().map(IpAddr::to_string).collect())
}

/// Make what is missing, about to end, or not for this computer's current names
/// and addresses.
fn ensure(config: &WebConfig, now: OffsetDateTime) -> Result<Made> {
    let (names, addresses) = wanted(config);
    let all: Vec<String> = names.iter().chain(&addresses).cloned().collect();
    let renew_at = (now + Duration::days(RENEW_BEFORE_DAYS)).unix_timestamp();
    let kept = load().filter(|made| {
        made.authority_ends > renew_at && names.iter().all(|name| made.allowed.contains(name))
    });
    if let Some(made) = &kept
        && made.ends > renew_at
        && all.iter().all(|name| made.names.contains(name))
    {
        return Ok(kept.expect("just looked at"));
    }

    let _lock = files::lock_secrets()?;
    let (authority_name, authority, authority_key, allowed, authority_ends) = match kept {
        Some(made) => (
            made.authority_name,
            made.authority,
            KeyPair::from_pem(&made.authority_key)?,
            made.allowed,
            made.authority_ends,
        ),
        None => {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
            let ends = now + Duration::days(AUTHORITY_DAYS);
            let name = host::hostname().map_or_else(
                || "muxel on this computer".to_string(),
                |name| format!("muxel on {name}"),
            );
            let mut params = authority_params(&name);
            params.not_before = now - Duration::days(1);
            params.not_after = ends;
            params.name_constraints = Some(NameConstraints {
                permitted_subtrees: names
                    .iter()
                    .cloned()
                    .map(GeneralSubtree::DnsName)
                    .chain(PRIVATE_NETWORKS.iter().map(|(network, prefix)| {
                        GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(*network, *prefix))
                    }))
                    .collect(),
                excluded_subtrees: Vec::new(),
            });
            let certificate = params.self_signed(&key)?.pem();
            (name, certificate, key, names, ends.unix_timestamp())
        }
    };

    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let ends = now + Duration::days(CERTIFICATE_DAYS);
    let mut params = CertificateParams::new(all.clone())?;
    params.distinguished_name = distinguished_name("muxel web panel");
    params.not_before = now - Duration::days(1);
    params.not_after = ends;
    params.use_authority_key_identifier_extension = true;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let issuer = authority_params(&authority_name);
    let certificate = params
        .signed_by(&key, &Issuer::from_params(&issuer, &authority_key))?
        .pem();
    let made = Made {
        authority_name,
        authority,
        authority_key: authority_key.serialize_pem(),
        allowed,
        authority_ends,
        certificate,
        key: key.serialize_pem(),
        names: all,
        ends: ends.unix_timestamp(),
    };
    files::write_private(&made_path()?, &serde_json::to_vec(&made)?)?;
    Ok(made)
}

/// What signing needs to know of the authority, the same each time.
fn authority_params(name: &str) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = distinguished_name(name);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params
}

fn distinguished_name(common: &str) -> DistinguishedName {
    let mut name = DistinguishedName::new();
    name.push(DnType::OrganizationName, "muxel");
    name.push(DnType::CommonName, common);
    name
}

/// What to present to browsers now.
pub(crate) fn server_config(config: &WebConfig) -> Result<Arc<ServerConfig>> {
    let (certificate, key) = match (&config.certificate, &config.key) {
        (Some(certificate), Some(key)) => (
            std::fs::read(certificate).with_context(|| format!("reading {certificate}"))?,
            std::fs::read(key).with_context(|| format!("reading {key}"))?,
        ),
        _ => {
            let made = ensure(config, OffsetDateTime::now_utc())?;
            (made.certificate.into_bytes(), made.key.into_bytes())
        }
    };
    let chain = CertificateDer::pem_slice_iter(&certificate)
        .collect::<Result<Vec<_>, _>>()
        .context("the certificate file")?;
    anyhow::ensure!(!chain.is_empty(), "no certificate in the certificate file");
    let key = PrivateKeyDer::from_pem_slice(&key).context("the key file")?;
    let mut tls = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("the certificate and its key")?;
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(tls))
}

/// The authority's certificate (PEM), for a device to trust. `None` with the
/// user's own certificate, or before the panel first ran.
pub fn authority_certificate(config: &WebConfig) -> Option<String> {
    if config.certificate.is_some() {
        return None;
    }
    load().map(|made| made.authority)
}

pub(crate) fn authority_der(config: &WebConfig) -> Option<Vec<u8>> {
    let pem = authority_certificate(config)?;
    let der = CertificateDer::from_pem_slice(pem.as_bytes()).ok()?;
    Some(der.to_vec())
}

/// The SHA-256 of [`authority_certificate`], as devices show it. The certificate
/// comes over a connection that the device can't trust yet, so this is how to tell
/// that it is the right one.
pub fn authority_fingerprint(config: &WebConfig) -> Option<String> {
    let bytes = Sha256::digest(authority_der(config)?);
    let pairs: Vec<String> = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    Some(pairs.join(":"))
}

/// Forget the authority. The next one has to be trusted again by every device.
pub fn reset_authority() -> Result<()> {
    let _lock = files::lock_secrets()?;
    match std::fs::remove_file(made_path()?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::{authority_fingerprint, ensure, is_private, is_top_level, server_config};
    use muxel_core::web::WebConfig;
    use time::{Duration, OffsetDateTime};

    #[test]
    fn private_networks_only() {
        for private in [
            "127.0.0.1",
            "10.1.2.3",
            "172.31.0.1",
            "192.168.0.9",
            "100.100.1.1",
            "::1",
            "fd00::1",
        ] {
            assert!(is_private(private.parse().unwrap()), "{private}");
        }
        for public in [
            "8.8.8.8",
            "172.32.0.1",
            "192.169.0.1",
            "100.128.0.1",
            "2001:db8::1",
            "::2",
        ] {
            assert!(!is_private(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn a_computer_named_like_a_top_level_domain_gets_no_authority_over_it() {
        assert!(is_top_level("dev") && is_top_level("com"));
        assert!(!is_top_level("desk") && !is_top_level("dev.local") && !is_top_level(""));
    }

    #[test]
    fn the_authority_stays_while_the_certificate_is_renewed() {
        let root = std::env::temp_dir().join(format!("muxel-web-{}", uuid::Uuid::new_v4()));
        let _guard = muxel_store::test_support::set_root(root.clone());
        let mut config = WebConfig::default();
        let now = OffsetDateTime::now_utc();
        let first = ensure(&config, now).unwrap();
        assert!(first.names.contains(&"127.0.0.1".to_string()));
        assert_eq!(ensure(&config, now).unwrap().certificate, first.certificate);

        let later = ensure(&config, now + Duration::days(380)).unwrap();
        assert_ne!(later.certificate, first.certificate);
        assert_eq!(later.authority, first.authority);

        // The authority can't sign for a name it wasn't made for.
        config.hostnames = vec!["desk.example.net".into()];
        let renamed = ensure(&config, now).unwrap();
        assert_ne!(renamed.authority, first.authority);
        assert!(renamed.names.contains(&"desk.example.net".to_string()));
        server_config(&config).unwrap();
        let fingerprint = authority_fingerprint(&config).unwrap();
        assert_eq!(fingerprint.len(), 32 * 3 - 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}
