use super::{Error, Result};
use crate::paths::Paths;
use airship_protocol::ipc::{Endpoint, HostHome};
use rustls::{
    RootCertStore,
    client::WebPkiServerVerifier,
    client::danger::ServerCertVerifier,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    sync::Arc,
};

pub struct ServiceIdentity {
    pub(crate) endpoint: Endpoint,
    pub(crate) certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

pub fn server_name(identity: &HostHome) -> Result<ServerName<'static>> {
    if identity.host.is_empty()
        || identity.host.len() > 32
        || identity.home.is_empty()
        || identity.home.len() > 4096
    {
        return Err(Error::Delegation);
    }
    let bytes = serde_json::to_vec(identity).map_err(|_| Error::Delegation)?;
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ServerName::try_from(format!(
        "h{}.h{}.airship.invalid",
        &digest[..32],
        &digest[32..]
    ))
    .map_err(|_| Error::Delegation)
}

pub(crate) fn verify_certificate(
    certificate: &CertificateDer<'static>,
    identity: &HostHome,
) -> Result<()> {
    let roots = roots(certificate)?;
    let verifier = WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::new(rustls::crypto::ring::default_provider()),
    )
    .build()
    .map_err(|_| Error::Authentication)?;
    verifier
        .verify_server_cert(
            certificate,
            &[],
            &server_name(identity)?,
            &[],
            UnixTime::now(),
        )
        .map_err(|_| Error::Authentication)?;
    Ok(())
}

pub(crate) fn roots(certificate: &CertificateDer<'static>) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    roots
        .add(certificate.clone())
        .map_err(|_| Error::Authentication)?;
    Ok(roots)
}

impl ServiceIdentity {
    pub fn generate(paths: &Paths, host: &str, generation: &str) -> Result<Self> {
        Self::generate_with_sync(paths, host, generation, &mut |_, file| file.sync_all())
    }

    pub(super) fn generate_with_sync(
        paths: &Paths,
        host: &str,
        generation: &str,
        sync: &mut impl FnMut(&std::path::Path, &File) -> std::io::Result<()>,
    ) -> Result<Self> {
        paths.validate().map_err(|_| Error::Identity)?;
        let owner = paths.acquire_owner().map_err(|_| Error::Identity)?;
        Self::generate_owned(paths, host, generation, &owner, sync)
    }

    pub(crate) fn generate_owned(
        paths: &Paths,
        host: &str,
        generation: &str,
        owner: &crate::paths::OwnerLock,
        sync: &mut impl FnMut(&std::path::Path, &File) -> std::io::Result<()>,
    ) -> Result<Self> {
        Self::generate_at(paths, host, generation, owner, "identity", None, sync)
    }

    pub(crate) fn generate_at(
        paths: &Paths,
        host: &str,
        generation: &str,
        owner: &crate::paths::OwnerLock,
        directory: &str,
        alternate: Option<&str>,
        sync: &mut impl FnMut(&std::path::Path, &File) -> std::io::Result<()>,
    ) -> Result<Self> {
        owner.validate().map_err(|_| Error::Identity)?;
        let endpoint = Endpoint {
            identity: HostHome {
                host: host.into(),
                home: paths.home().to_str().ok_or(Error::Identity)?.to_owned(),
            },
            generation: generation.into(),
        };
        let name = match server_name(&endpoint.identity)? {
            ServerName::DnsName(name) => name.as_ref().to_owned(),
            _ => return Err(Error::Identity),
        };
        let key = rcgen::KeyPair::generate().map_err(|_| Error::Identity)?;
        let mut names = vec![name];
        if let Some(host) = alternate {
            let alias = HostHome {
                host: host.into(),
                home: endpoint.identity.home.clone(),
            };
            match server_name(&alias)? {
                ServerName::DnsName(name) => names.push(name.as_ref().to_owned()),
                _ => return Err(Error::Identity),
            }
        }
        let mut params = rcgen::CertificateParams::new(names).map_err(|_| Error::Identity)?;
        params.extended_key_usages = vec![
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let cert = params.self_signed(&key).map_err(|_| Error::Identity)?;
        let dir = paths.home().join(directory);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        for (name, bytes) in [
            ("service.der", cert.der().to_vec()),
            ("service.pk8", key.serialize_der()),
        ] {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join(name))?;
            file.write_all(&bytes)?;
            sync(&dir.join(name), &file)?;
        }
        let directory_file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
            .open(&dir)?;
        sync(&dir, &directory_file)?;
        let parent = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
            .open(paths.home())?;
        sync(paths.home(), &parent)?;
        Self::load_at(paths, endpoint, directory)
    }

    pub fn load(paths: &Paths, endpoint: Endpoint) -> Result<Self> {
        Self::load_at(paths, endpoint, "identity")
    }

    pub(crate) fn load_at(paths: &Paths, endpoint: Endpoint, directory: &str) -> Result<Self> {
        paths.validate().map_err(|_| Error::Identity)?;
        if Some(endpoint.identity.home.as_str()) != paths.home().to_str()
            || endpoint.generation.is_empty()
        {
            return Err(Error::Identity);
        }
        let dir = paths.home().join(directory);
        let owner = fs::metadata(paths.home())?.uid();
        let metadata = fs::symlink_metadata(&dir)?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != owner
            || metadata.mode() & 0o077 != 0
        {
            return Err(Error::Identity);
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
            .open(&dir)?;
        let opened = directory.metadata()?;
        if (opened.dev(), opened.ino()) != (metadata.dev(), metadata.ino()) {
            return Err(Error::Identity);
        }
        let read = |name: &str| -> Result<Vec<u8>> {
            let descriptor = nix::fcntl::openat(
                &directory,
                name,
                nix::fcntl::OFlag::O_RDONLY
                    | nix::fcntl::OFlag::O_NOFOLLOW
                    | nix::fcntl::OFlag::O_NONBLOCK,
                nix::sys::stat::Mode::empty(),
            )
            .map_err(|_| Error::Identity)?;
            let file = fs::File::from(descriptor);
            let meta = file.metadata()?;
            if !meta.is_file()
                || meta.uid() != owner
                || meta.nlink() != 1
                || meta.mode() & 0o077 != 0
                || meta.len() > 65536
            {
                return Err(Error::Identity);
            }
            let mut bytes = Vec::new();
            file.take(65537).read_to_end(&mut bytes)?;
            if bytes.len() > 65536 {
                return Err(Error::Identity);
            }
            Ok(bytes)
        };
        let certificate = CertificateDer::from(read("service.der")?);
        verify_certificate(&certificate, &endpoint.identity)?;
        let identity = Self {
            endpoint,
            certificate,
            key: PrivatePkcs8KeyDer::from(read("service.pk8")?).into(),
        };
        let provider = rustls::crypto::ring::default_provider();
        let signing = rustls::sign::CertifiedKey::from_der(
            vec![identity.certificate.clone()],
            identity.key(),
            &provider,
        )
        .map_err(|_| Error::Identity)?;
        signing.keys_match().map_err(|_| Error::Identity)?;
        Ok(identity)
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
    pub fn certificate(&self) -> Vec<u8> {
        self.certificate.to_vec()
    }
    pub(crate) fn key(&self) -> PrivateKeyDer<'static> {
        self.key.clone_key()
    }
}
