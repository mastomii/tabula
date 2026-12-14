// SSH tunnels: a local port forward through an SSH server to the database.
//
// `route` opens the tunnel and returns a copy of the connection config pointed at it, so every
// engine works through SSH unchanged. HTTP engines keep their real host name (TLS certificates
// are checked against it) and are routed to the tunnel by the HTTP client's resolver instead.
//
// Server host keys are verified: first against ~/.ssh/known_hosts, then against Tabula's own
// known_hosts file in its data folder. An unknown host is trusted on first use and recorded
// there; a changed key is refused.

use crate::driver::ConnConfig;

#[cfg(feature = "ssh")]
pub use imp::Tunnel;

/// Without the `ssh` feature a tunnel can never be opened.
#[cfg(not(feature = "ssh"))]
pub struct Tunnel;

/// Open the tunnel `cfg` asks for, if any. Returns the tunnel (kept alive by the caller) and
/// the config to hand to the engine.
pub fn route(cfg: &ConnConfig) -> Result<(Option<Tunnel>, Option<ConnConfig>), String> {
    let Some(ssh) = &cfg.ssh else {
        super::util::set_http_route(None);
        return Ok((None, None));
    };
    if !cfg.driver.tunnels() {
        return Err(format!("{} connections cannot go through SSH", cfg.driver.label()));
    }
    if !cfg.param("uri").is_empty() {
        return Err("A MongoDB connection URI cannot be combined with SSH: \
                    use host and port, or remove the SSH settings"
            .into());
    }
    #[cfg(not(feature = "ssh"))]
    {
        let _ = ssh;
        Err(super::not_built(cfg.driver, "ssh"))
    }
    #[cfg(feature = "ssh")]
    {
        let target_host = cfg.host_or_local().to_string();
        let target_port = cfg.port_or_default();
        let tunnel = Tunnel::open(ssh, &target_host, target_port)?;
        let mut routed = cfg.clone();
        if cfg.driver.http() {
            // Keep the host for TLS and Host headers; only the TCP connection is redirected.
            super::util::set_http_route(Some(tunnel.local));
        } else {
            super::util::set_http_route(None);
            routed.host = "127.0.0.1".into();
            routed.port = tunnel.local.port();
        }
        Ok((Some(tunnel), Some(routed)))
    }
}

#[cfg(feature = "ssh")]
mod imp {
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use russh::client::{self, Handle};
    use russh::keys::{self, PrivateKeyWithHashAlg};
    use tokio::runtime::Runtime;

    use crate::driver::{SshAuth, SshConfig};

    /// A live port forward. Dropping it closes the listener and the SSH session.
    pub struct Tunnel {
        pub local: SocketAddr,
        runtime: Option<Runtime>,
    }

    impl Drop for Tunnel {
        fn drop(&mut self) {
            if let Some(rt) = self.runtime.take() {
                rt.shutdown_background();
            }
        }
    }

    const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

    impl Tunnel {
        pub fn open(ssh: &SshConfig, target_host: &str, target_port: u16) -> Result<Tunnel, String> {
            if ssh.host.trim().is_empty() {
                return Err("SSH host is empty".into());
            }
            if ssh.user.trim().is_empty() {
                return Err("SSH user is empty".into());
            }
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("tabula-ssh")
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let session = runtime.block_on(async {
                tokio::time::timeout(CONNECT_TIMEOUT, session(ssh))
                    .await
                    .map_err(|_| format!("SSH: no answer from {} within 15 seconds", ssh.host.trim()))?
            })?;
            let session = Arc::new(session);
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
                .map_err(|e| format!("SSH: cannot open a local port: {}", e))?;
            let local = listener.local_addr().map_err(|e| e.to_string())?;
            let target = (target_host.to_string(), target_port);
            runtime.spawn(async move {
                while let Ok((socket, peer)) = listener.accept().await {
                    let session = session.clone();
                    let (host, port) = target.clone();
                    tokio::spawn(async move {
                        let _ = forward(&session, socket, peer, &host, port).await;
                    });
                }
            });
            Ok(Tunnel { local, runtime: Some(runtime) })
        }
    }

    async fn forward(
        session: &Handle<Client>,
        mut socket: tokio::net::TcpStream,
        peer: SocketAddr,
        host: &str,
        port: u16,
    ) -> Result<(), russh::Error> {
        let channel =
            session.channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32).await?;
        let mut stream = channel.into_stream();
        let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
        Ok(())
    }

    /// Connect, verify the host key and authenticate.
    async fn session(ssh: &SshConfig) -> Result<Handle<Client>, String> {
        let host = ssh.host.trim().to_string();
        let port = ssh.port_or_default();
        let config = Arc::new(client::Config {
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 3,
            ..Default::default()
        });
        let verdict = Arc::new(Mutex::new(None));
        let handler = Client { host: host.clone(), port, verdict: verdict.clone() };
        let mut handle = match client::connect(config, (host.as_str(), port), handler).await {
            Ok(h) => h,
            Err(e) => {
                let why = verdict.lock().ok().and_then(|v| v.clone());
                return Err(why.unwrap_or_else(|| format!("SSH: cannot connect to {}:{}: {}", host, port, e)));
            }
        };
        let user = ssh.user.trim();
        let ok = match ssh.auth {
            SshAuth::Password => {
                handle.authenticate_password(user, ssh.password.as_str()).await.map_err(ssh_err)?.success()
            }
            SshAuth::Key => {
                let path = expand_home(ssh.key_path.trim());
                if ssh.key_path.trim().is_empty() {
                    return Err("SSH: choose a private key file".into());
                }
                let passphrase = Some(ssh.password.as_str()).filter(|p| !p.is_empty());
                let key = keys::load_secret_key(&path, passphrase).map_err(|e| match e {
                    keys::Error::KeyIsEncrypted => "SSH: the key is protected by a passphrase; enter it".to_string(),
                    e => format!("SSH: cannot read the key {}: {}", path.display(), e),
                })?;
                let hash = handle.best_supported_rsa_hash().await.map_err(ssh_err)?.flatten();
                let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
                handle.authenticate_publickey(user, key).await.map_err(ssh_err)?.success()
            }
            SshAuth::Agent => agent_auth(&mut handle, user).await?,
        };
        if !ok {
            return Err(format!(
                "SSH: {}@{} rejected the {}",
                user,
                host,
                match ssh.auth {
                    SshAuth::Password => "password",
                    SshAuth::Key => "key",
                    SshAuth::Agent => "agent's keys",
                }
            ));
        }
        Ok(handle)
    }

    /// Try every key the running agent offers.
    async fn agent_auth(handle: &mut Handle<Client>, user: &str) -> Result<bool, String> {
        #[cfg(windows)]
        {
            // The Windows OpenSSH agent first, then Pageant.
            if let Ok(agent) = keys::agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await
            {
                if try_agent(handle, user, agent).await? {
                    return Ok(true);
                }
            }
            match keys::agent::client::AgentClient::connect_pageant().await {
                Ok(agent) => try_agent(handle, user, agent).await,
                Err(_) => Err("SSH: no agent is running (start the OpenSSH Authentication Agent service \
                               or Pageant, and add your key)"
                    .into()),
            }
        }
        #[cfg(not(windows))]
        {
            let agent = keys::agent::client::AgentClient::connect_env()
                .await
                .map_err(|_| "SSH: no agent found (SSH_AUTH_SOCK is not set)".to_string())?;
            try_agent(handle, user, agent).await
        }
    }

    async fn try_agent<S>(
        handle: &mut Handle<Client>,
        user: &str,
        mut agent: keys::agent::client::AgentClient<S>,
    ) -> Result<bool, String>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let identities = agent.request_identities().await.map_err(|e| format!("SSH agent: {}", e))?;
        if identities.is_empty() {
            return Err("SSH: the agent holds no keys".into());
        }
        let hash = handle.best_supported_rsa_hash().await.map_err(ssh_err)?.flatten();
        for id in identities {
            let keys::agent::AgentIdentity::PublicKey { key, .. } = id else { continue };
            if let Ok(r) = handle.authenticate_publickey_with(user, key, hash, &mut agent).await {
                if r.success() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn ssh_err(e: russh::Error) -> String {
        format!("SSH: {}", e)
    }

    pub(crate) fn expand_home(path: &str) -> PathBuf {
        match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            Some(rest) => {
                let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
                PathBuf::from(home).join(rest)
            }
            None => PathBuf::from(path),
        }
    }

    /// Tabula's own record of trusted SSH host keys.
    fn known_hosts_file() -> PathBuf {
        crate::store::data_dir().join("known_hosts")
    }

    /// The client side of the session: only the host key check is customised.
    struct Client {
        host: String,
        port: u16,
        /// Why the host was refused, for the error message.
        verdict: Arc<Mutex<Option<String>>>,
    }

    impl client::Handler for Client {
        type Error = russh::Error;

        async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            let russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } = key else {
                self.refuse("SSH: host certificates are not supported");
                return Ok(false);
            };
            match check_host_key(&self.host, self.port, key) {
                Ok(()) => Ok(true),
                Err(why) => {
                    self.refuse(&why);
                    Ok(false)
                }
            }
        }
    }

    impl Client {
        fn refuse(&self, why: &str) {
            if let Ok(mut v) = self.verdict.lock() {
                *v = Some(why.to_string());
            }
        }
    }

    /// Known in either file: accept. Changed in either: refuse. Unknown: record and accept.
    pub(crate) fn check_host_key(host: &str, port: u16, key: &keys::PublicKey) -> Result<(), String> {
        let ours = known_hosts_file();
        let theirs = dirs_home().map(|h| h.join(".ssh").join("known_hosts"));
        for file in theirs.iter().chain(std::iter::once(&ours)) {
            if !file.exists() {
                continue;
            }
            match keys::check_known_hosts_path(host, port, key, file) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(keys::Error::KeyChanged { line }) => {
                    return Err(format!(
                        "SSH: the host key of {} has CHANGED since it was last seen (line {} of {}). \
                         This can mean someone is intercepting the connection. If the server was \
                         reinstalled, remove that line and connect again.",
                        host,
                        line,
                        file.display()
                    ))
                }
                Err(_) => {}
            }
        }
        keys::known_hosts::learn_known_hosts_path(host, port, key, &ours)
            .map_err(|e| format!("SSH: cannot record the host key in {}: {}", ours.display(), e))
    }

    fn dirs_home() -> Option<PathBuf> {
        std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from)
    }
}

#[cfg(all(test, feature = "ssh"))]
mod tests {
    use super::imp::*;
    use crate::driver::{ConnConfig, Driver, SshAuth, SshConfig};

    #[test]
    fn home_is_expanded() {
        let p = expand_home("~/.ssh/id_ed25519");
        assert!(p.ends_with(".ssh/id_ed25519") || p.ends_with(r".ssh\id_ed25519"));
        assert!(!p.to_string_lossy().starts_with('~'));
        assert_eq!(expand_home("C:/keys/a").to_string_lossy(), "C:/keys/a");
    }

    #[test]
    fn engines_that_cannot_tunnel_are_refused() {
        let mut c = ConnConfig::new(1, Driver::Cassandra);
        c.ssh = Some(SshConfig { host: "h".into(), user: "u".into(), ..Default::default() });
        assert!(super::route(&c).err().unwrap().contains("cannot go through SSH"));
        let mut c = ConnConfig::new(1, Driver::MongoDb);
        c.params.insert("uri".into(), "mongodb+srv://x".into());
        c.ssh = Some(SshConfig::default());
        assert!(super::route(&c).err().unwrap().contains("URI"));
    }

    // --- live: an OpenSSH server in front of databases that are not published to the host ---
    //   ssh-keygen -t ed25519 -N "" -f key;  ssh-keygen -t ed25519 -N rahasia -f keyp
    //   docker network create tabula-ssh-net
    //   docker run -d --rm --name tabula-test-sshpg --network tabula-ssh-net -e POSTGRES_PASSWORD=tabula postgres:17-alpine
    //   docker run -d --rm --name tabula-test-sshch --network tabula-ssh-net -e CLICKHOUSE_PASSWORD=tabula clickhouse/clickhouse-server
    //   docker run -d --rm --name tabula-test-ssh --network tabula-ssh-net -p 127.0.0.1:22022:22 \
    //     -e PUBS="$(cat key.pub keyp.pub)" alpine:3 sh -c 'apk add openssh && ssh-keygen -A && adduser -D tab &&
    //     echo tab:sshpass | chpasswd && mkdir -p /home/tab/.ssh && printf "%s\n" "$PUBS" > /home/tab/.ssh/authorized_keys &&
    //     chown -R tab /home/tab/.ssh &&
    //     exec /usr/sbin/sshd -D -e -o PasswordAuthentication=yes -o AllowTcpForwarding=yes'
    //   TABULA_SSH_KEYS=path/to/dir cargo test -- --ignored live_ssh
    fn live_cfg(auth: SshAuth) -> ConnConfig {
        let mut c = ConnConfig::new(1, Driver::Postgres);
        c.host = "tabula-test-sshpg".into();
        c.user = "postgres".into();
        c.password = "tabula".into();
        c.ssl = crate::driver::SslPref::Disable;
        let keys = std::path::PathBuf::from(std::env::var("TABULA_SSH_KEYS").unwrap_or_default());
        c.ssh = Some(SshConfig {
            host: "127.0.0.1".into(),
            port: 22022,
            user: "tab".into(),
            auth,
            key_path: keys.join("key").to_string_lossy().into(),
            password: if auth == SshAuth::Password { "sshpass".into() } else { String::new() },
        });
        c
    }

    #[test]
    #[ignore = "needs the SSH + Postgres containers described above"]
    fn live_ssh_password_and_key() {
        let home = std::env::temp_dir().join(format!("tabula-ssh-test-{}", std::process::id()));
        std::env::set_var("TABULA_HOME", &home);
        for auth in [SshAuth::Password, SshAuth::Key] {
            let mut b =
                crate::driver::Backend::connect(&live_cfg(auth)).unwrap_or_else(|e| panic!("{:?}: {}", auth, e));
            assert!(b.version.contains("PostgreSQL"), "{}", b.version);
            let rs = b.run("SELECT 40 + 2 AS answer").unwrap();
            assert_eq!(rs.text(0, 0), "42");
        }
        // A key protected by a passphrase: refused without it, accepted with it.
        let mut c = live_cfg(SshAuth::Key);
        let ssh = c.ssh.as_mut().unwrap();
        ssh.key_path = ssh.key_path.replace("key", "keyp");
        let err = crate::driver::Backend::connect(&c).err().unwrap();
        assert!(err.contains("passphrase"), "{}", err);
        c.ssh.as_mut().unwrap().password = "rahasia".into();
        crate::driver::Backend::connect(&c).unwrap();
        // An HTTP engine keeps its host name and is routed through the tunnel.
        let mut ch = live_cfg(SshAuth::Password);
        ch.driver = Driver::ClickHouse;
        ch.host = "tabula-test-sshch".into();
        ch.port = 8123;
        ch.user = "default".into();
        let mut b = crate::driver::Backend::connect(&ch).unwrap_or_else(|e| panic!("ClickHouse: {}", e));
        assert_eq!(b.run("SELECT 40 + 2").unwrap().text(0, 0), "42");
        // The host key was recorded on first use and is accepted again.
        assert!(std::fs::read_to_string(home.join("known_hosts")).unwrap().contains("[127.0.0.1]:22022"));
        // A wrong password is refused with a clear message.
        let mut bad = live_cfg(SshAuth::Password);
        bad.ssh.as_mut().unwrap().password = "nope".into();
        let err = crate::driver::Backend::connect(&bad).err().unwrap();
        assert!(err.contains("rejected the password"), "{}", err);
        // A changed host key is refused.
        let kh = home.join("known_hosts");
        let text = std::fs::read_to_string(&kh).unwrap();
        let forged: String = text
            .lines()
            .map(|l| {
                let mut parts: Vec<&str> = l.splitn(3, ' ').collect();
                let fake = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
                if parts.len() == 3 && parts[1] == "ssh-ed25519" {
                    parts[2] = fake;
                }
                parts.join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&kh, forged).unwrap();
        let err = crate::driver::Backend::connect(&live_cfg(SshAuth::Password)).err().unwrap();
        assert!(err.contains("CHANGED"), "{}", err);
        let _ = std::fs::remove_dir_all(&home);
    }
}
