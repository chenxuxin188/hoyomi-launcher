//! The servers a download comes from: every address of the CDN, each with
//! connections of its own.

use super::*;

/// One address of the CDN, with its own connections.
pub(super) struct Edge {
    pub(super) client: reqwest::Client,
    /// Requests in a row that failed or crawled.
    pub(super) fails: AtomicU32,
    /// Left alone until then, after too many of those.
    pub(super) rest_until: Mutex<Option<Instant>>,
}

impl Edge {
    pub(super) fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            fails: AtomicU32::new(0),
            rest_until: Mutex::new(None),
        }
    }

    pub(super) fn resting(&self, now: Instant) -> bool {
        self.rest_until.lock().is_some_and(|until| now < until)
    }

    pub(super) fn failed(&self) {
        if self.fails.fetch_add(1, Ordering::Relaxed) + 1 >= 3 {
            // One more failure after the rest sends it straight back.
            self.fails.store(2, Ordering::Relaxed);
            *self.rest_until.lock() = Some(Instant::now() + Duration::from_secs(30));
        }
    }

    pub(super) fn worked(&self) {
        self.fails.store(0, Ordering::Relaxed);
    }
}

fn client_builder() -> reqwest::ClientBuilder {
    crate::trust::with_windows(reqwest::Client::builder())
        // A chunk is checked against the manifest whatever it came over, but
        // the server is not to be made to talk to just anything.
        .https_only(true)
        .user_agent(USER_AGENT)
        // HTTP/1.1 on purpose: many independent TCP streams beat one
        // multiplexed HTTP/2 connection for bulk throughput.
        .http1_only()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(HARD_MAX_CONNS * 2)
        .pool_idle_timeout(Duration::from_secs(45))
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
}

/// The addresses every chunk source is served from: one list per source,
/// shared by the sources that have the same host.
pub(super) async fn resolve_edges(plan: &Plan) -> Vec<Arc<Vec<Edge>>> {
    let mut by_prefix: HashMap<&str, Arc<Vec<Edge>>> = HashMap::new();
    let mut out = Vec::new();
    for s in &plan.sources {
        if !by_prefix.contains_key(s.prefix.as_str()) {
            let edges = clients_for(&s.prefix).await.into_iter().map(Edge::new).collect();
            by_prefix.insert(&s.prefix, Arc::new(edges));
        }
        out.push(by_prefix[s.prefix.as_str()].clone());
    }
    out
}

/// Build one client per address the CDN host resolves to.
async fn clients_for(prefix: &str) -> Vec<reqwest::Client> {
    let mut out = Vec::new();
    if let Ok(url) = reqwest::Url::parse(prefix) {
        if let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) {
            if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
                let all: Vec<SocketAddr> = addrs.collect();
                let mut picked: Vec<SocketAddr> = Vec::new();
                // Prefer IPv4; fall back to IPv6 only if that is all there is.
                for want_v4 in [true, false] {
                    for a in &all {
                        if a.is_ipv4() == want_v4 && !picked.contains(a) {
                            picked.push(*a);
                        }
                    }
                    if !picked.is_empty() {
                        break;
                    }
                }
                for addr in picked.into_iter().take(8) {
                    if let Ok(c) = client_builder().resolve(host, addr).build() {
                        out.push(c);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        if let Ok(c) = client_builder().build() {
            out.push(c);
        }
    }
    out
}
