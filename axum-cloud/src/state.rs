//! Global application state and server handle.
//!
//! Populate [`GlobalState`], attach it to the router with
//! `Router::with_state(state.build())`, and let [`ServerHandle`] own the server lifecycle.
//!
//! # Example
//!
//! ```rust
//! use std::sync::Arc;
//!
//! use axum_cloud::{
//!     axum::{Router, extract::State, routing::get},
//!     state::{App, GlobalState, ServerHandle},
//! };
//!
//! async fn shutdown(State(state): State<Arc<GlobalState>>) -> &'static str {
//!     state.server.stop(true);
//!     "shutting down"
//! }
//!
//! #[tokio::main]
//! async fn main() {
//!     let state = GlobalState {
//!         server: ServerHandle::default(),
//!         ..Default::default()
//!     }
//!     .build();
//!
//!     let router = Router::new()
//!         .route("/shutdown", get(shutdown))
//!         .with_state(state.clone());
//!
//!     // `GET /shutdown` calls `stop(true)`; stop here so the example finishes.
//!     let stopper = state.clone();
//!     tokio::spawn(async move { stopper.server.stop(true) });
//!
//!     let app = App::new(router, state);
//!     let server = app.bind("127.0.0.1:0").await.unwrap();
//!     server.start().await.unwrap();
//! }
//! ```
use std::{
    convert::Infallible,
    future::{Future, IntoFuture},
    io,
    net::SocketAddr,
    sync::Arc,
};

use axum::{
    extract::Request,
    response::{IntoResponse, Response},
    routing::Route,
};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use tokio::sync::watch;
use tower::{Layer, Service};

#[cfg(feature = "memorydb")]
use crate::memorydb::{MemoryDB, default::DefaultBackend};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopSignal {
    Graceful,
    Force,
}

/// Shared application state, stored as axum `State<Arc<GlobalState>>`.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
///
/// use axum_cloud::{
///     axum::{Router, extract::State, routing::get},
///     state::{GlobalState, ServerHandle},
/// };
///
/// async fn status(State(state): State<Arc<GlobalState>>) -> String {
///     format!("running: {}", *state.server.running.read())
/// }
///
/// let state = GlobalState {
///     server: ServerHandle::default(),
///     ..Default::default()
/// }
/// .build();
/// let app: Router = Router::new().route("/", get(status)).with_state(state);
/// ```
pub struct GlobalState {
    #[cfg(feature = "memorydb")]
    /// Shared key-value database (sessions, CSRF tokens, ...).
    pub memorydb: Arc<dyn MemoryDB>,

    #[cfg(feature = "i18n")]
    /// Default locale; used when the request middleware cannot identify a language.
    pub locale: crate::i18n::Locale,

    #[cfg(feature = "config")]
    /// Application configuration loaded through the `config` crate.
    pub config: config::Config,

    /// Handle server state.
    pub server: ServerHandle,
}

impl Default for GlobalState {
    fn default() -> Self {
        Self {
            #[cfg(feature = "memorydb")]
            memorydb: Arc::new(DefaultBackend::new()),
            #[cfg(feature = "i18n")]
            locale: crate::i18n::Locale::new("en-US"),
            #[cfg(feature = "config")]
            config: config::Config::default(),
            server: ServerHandle::default(),
        }
    }
}

impl GlobalState {
    /// Wrap the state into an `Arc` for `Router::with_state(...)`.
    pub fn build(self) -> Arc<Self> {
        Arc::new(self)
    }
}

/// Owns the running server: start/stop timestamps, running flag and the stop signal.
///
/// See the [module-level example](self) for a complete server setup.
pub struct ServerHandle {
    signal: watch::Sender<Option<StopSignal>>,

    /// Whether server is running (never received stop signals).
    pub running: RwLock<bool>,
    /// Server start timestamp.
    pub start_time: RwLock<DateTime<Utc>>,
    /// Server stop timestamp.
    pub stop_time: RwLock<Option<DateTime<Utc>>>,
}

impl Default for ServerHandle {
    fn default() -> Self {
        let (signal, _) = watch::channel(None);
        Self {
            signal,
            running: RwLock::new(false),
            start_time: RwLock::new(DateTime::<Utc>::default()),
            stop_time: RwLock::new(None),
        }
    }
}

impl ServerHandle {
    /// Runs `server` to completion while recording the server state.
    ///
    /// `server` is typically
    /// `axum::serve(listener, app).with_graceful_shutdown(handle.shutdown_signal())`.
    /// Stop signals received before `start` are honored immediately.
    ///
    /// See the [module-level example](self) for a complete server setup.
    pub async fn start<F>(&self, server: F) -> io::Result<()>
    where
        F: IntoFuture<Output = io::Result<()>>,
    {
        *self.running.write() = true;
        *self.start_time.write() = Utc::now();

        let server = server.into_future();
        tokio::pin!(server);

        let mut signal = self.signal.subscribe();
        tokio::select! {
            res = &mut server => res,
            _ = wait_for_force(&mut signal) => Ok(()),
        }
    }

    /// Sends a stop signal to the server.
    ///
    /// `running`/`stop_time` are always updated. A graceful stop lets `axum::serve` finish
    /// in-flight requests (requires the server to be built with [`Self::shutdown_signal`]);
    /// a forced stop drops the server future immediately.
    ///
    /// # Example
    ///
    /// ```rust
    /// use axum_cloud::state::ServerHandle;
    ///
    /// let handle = ServerHandle::default();
    /// handle.stop(true);
    ///
    /// assert!(!*handle.running.read());
    /// assert!(handle.stop_time.read().is_some());
    /// ```
    pub fn stop(&self, graceful: bool) {
        *self.running.write() = false;
        *self.stop_time.write() = Some(Utc::now());
        self.signal.send_replace(Some(if graceful {
            StopSignal::Graceful
        } else {
            StopSignal::Force
        }));
    }

    /// Creates a future that resolves once a stop signal is sent.
    ///
    /// Pass it to `axum::serve(...).with_graceful_shutdown(...)`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use axum_cloud::state::ServerHandle;
    ///
    /// # #[tokio::main]
    /// # async fn main() {
    /// let handle = ServerHandle::default();
    /// let signal = handle.shutdown_signal();
    ///
    /// handle.stop(true);
    /// signal.await;
    /// # }
    /// ```
    pub fn shutdown_signal(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut signal = self.signal.subscribe();
        async move {
            let _ = signal.wait_for(|sig| sig.is_some()).await;
        }
    }
}

async fn wait_for_force(signal: &mut watch::Receiver<Option<StopSignal>>) {
    let _ = signal.wait_for(|sig| *sig == Some(StopSignal::Force)).await;
}

/// Application wrapper pairing an axum [`Router`](axum::Router) with its shared
/// [`GlobalState`].
///
/// Layers can be attached with [`Self::layer`]; [`Self::bind`] binds a TCP listener and
/// returns a [`Server`] that runs the app with graceful shutdown driven by
/// [`ServerHandle`].
#[derive(Clone)]
pub struct App {
    router: axum::Router,
    state: Arc<GlobalState>,
    ctrl_c: bool,
}

impl App {
    /// Create an app from a router and its shared state.
    pub fn new(router: axum::Router, state: Arc<GlobalState>) -> Self {
        Self {
            router,
            state,
            ctrl_c: false,
        }
    }

    /// Enable or disable handling termination signals in [`Server::start`] (disabled
    /// by default).
    ///
    /// When enabled, Ctrl-C (and `SIGTERM` on Unix) requests a graceful stop via
    /// [`ServerHandle::stop`]`(true)`, letting in-flight requests finish; a second
    /// signal while shutdown is in progress forces an immediate stop via
    /// [`ServerHandle::stop`]`(false)`.
    pub fn with_ctrl_c(mut self, enabled: bool) -> Self {
        self.ctrl_c = enabled;
        self
    }

    /// Apply a Tower layer to the router, mirroring [`axum::Router::layer`].
    pub fn layer<L>(self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        Self {
            router: self.router.layer(layer),
            state: self.state,
            ctrl_c: self.ctrl_c,
        }
    }

    /// Access the underlying router.
    pub fn router(&self) -> &axum::Router {
        &self.router
    }

    /// Unwrap the app into its router.
    pub fn into_router(self) -> axum::Router {
        self.router
    }

    /// Access the shared state.
    pub fn state(&self) -> &Arc<GlobalState> {
        &self.state
    }

    /// Bind a TCP listener on `addr` and return a [`Server`] ready to start.
    pub async fn bind<A>(self, addr: A) -> io::Result<Server>
    where
        A: tokio::net::ToSocketAddrs,
    {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        Ok(self.serve(listener))
    }

    /// Use an existing TCP listener to build a [`Server`].
    pub fn serve(self, listener: tokio::net::TcpListener) -> Server {
        Server {
            state: self.state,
            ctrl_c: self.ctrl_c,
            transport: ServerTransport::Http {
                listener,
                router: self.router,
            },
        }
    }

    #[cfg(feature = "rustls")]
    /// Bind a TLS listener on `addr` using the given rustls configuration and return a
    /// [`Server`] ready to start.
    ///
    /// The peer address is exposed through axum's `ConnectInfo<SocketAddr>` just like
    /// [`Self::bind`]. Build the configuration with
    /// `axum_cloud::axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await`.
    pub async fn bind_rustls<A>(
        self,
        addr: A,
        config: axum_server::tls_rustls::RustlsConfig,
    ) -> io::Result<Server>
    where
        A: tokio::net::ToSocketAddrs,
    {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let listener = listener.into_std()?;
        let server = axum_server::from_tcp_rustls(listener, config)?;
        Ok(Server {
            state: self.state,
            ctrl_c: self.ctrl_c,
            transport: ServerTransport::Https {
                addr: local_addr,
                server: Box::new(server),
                router: self.router,
            },
        })
    }
}

impl Service<Request> for App {
    type Response = Response;
    type Error = Infallible;
    type Future = <axum::Router as Service<Request>>::Future;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        <axum::Router as Service<Request>>::poll_ready(&mut self.router, cx)
    }

    fn call(&mut self, req: Request) -> Self::Future {
        self.router.call(req)
    }
}

/// Bound application server, created by [`App::bind`], `App::bind_rustls` (with the
/// `rustls` feature) or [`App::serve`].
pub struct Server {
    state: Arc<GlobalState>,
    ctrl_c: bool,
    transport: ServerTransport,
}

enum ServerTransport {
    Http {
        listener: tokio::net::TcpListener,
        router: axum::Router,
    },
    #[cfg(feature = "rustls")]
    Https {
        addr: SocketAddr,
        server: Box<axum_server::Server<SocketAddr, axum_server::tls_rustls::RustlsAcceptor>>,
        router: axum::Router,
    },
}

impl Server {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.transport {
            ServerTransport::Http { listener, .. } => listener.local_addr(),
            #[cfg(feature = "rustls")]
            ServerTransport::Https { addr, .. } => Ok(*addr),
        }
    }

    /// Run the server until [`ServerHandle::stop`] is called.
    ///
    /// The peer address is exposed through axum's `ConnectInfo<SocketAddr>`, and
    /// stop signals from [`ServerHandle::stop`] trigger graceful shutdown. With
    /// [`App::with_ctrl_c`] enabled, Ctrl-C (and `SIGTERM` on Unix) triggers the same
    /// stop signals: the first signal stops gracefully and a second one forces an
    /// immediate stop.
    ///
    /// # Errors
    ///
    /// Returns any error produced by `axum::serve` (or `axum_server` for TLS).
    pub async fn start(self) -> io::Result<()> {
        let signal_task = if self.ctrl_c {
            let state = self.state.clone();
            Some(tokio::spawn(handle_termination_signals(state)))
        } else {
            None
        };
        let result = match self.transport {
            ServerTransport::Http { listener, router } => {
                let server = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(self.state.server.shutdown_signal());
                self.state.server.start(server).await
            }
            #[cfg(feature = "rustls")]
            ServerTransport::Https { server, router, .. } => {
                let handle = axum_server::Handle::<SocketAddr>::new();
                let shutdown_handle = handle.clone();
                let signal = self.state.server.shutdown_signal();
                let shutdown_task = tokio::spawn(async move {
                    signal.await;
                    shutdown_handle.graceful_shutdown(None);
                });
                let serve = server
                    .handle(handle)
                    .serve(router.into_make_service_with_connect_info::<SocketAddr>());
                let result = self.state.server.start(serve).await;
                shutdown_task.abort();
                result
            }
        };
        if let Some(task) = signal_task {
            task.abort();
        }
        result
    }
}

/// Wait for termination signals (Ctrl-C, and `SIGTERM` on Unix): the first requests a
/// graceful stop, the second forces one.
#[cfg(unix)]
async fn handle_termination_signals(state: Arc<GlobalState>) {
    use tokio::signal::unix::{SignalKind, signal};

    let (Ok(mut interrupt), Ok(mut terminate)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        return;
    };

    let mut stopping = false;
    loop {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        if stopping {
            state.server.stop(false);
            return;
        }
        stopping = true;
        state.server.stop(true);
    }
}

/// Wait for Ctrl-C: the first requests a graceful stop, the second forces one.
#[cfg(not(unix))]
async fn handle_termination_signals(state: Arc<GlobalState>) {
    let mut stopping = false;
    loop {
        if tokio::signal::ctrl_c().await.is_err() {
            return;
        }
        if stopping {
            state.server.stop(false);
            return;
        }
        stopping = true;
        state.server.stop(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(server: ServerHandle) -> GlobalState {
        GlobalState {
            server,
            ..Default::default()
        }
    }

    #[test]
    fn server_handle_defaults_and_stop() {
        let handle = ServerHandle::default();
        assert!(!*handle.running.read());
        assert_eq!(*handle.start_time.read(), DateTime::<Utc>::default());
        assert!(handle.stop_time.read().is_none());

        // Stopping without a started server only updates the state.
        handle.stop(true);
        assert!(!*handle.running.read());
        assert!(handle.stop_time.read().is_some());
    }

    #[test]
    fn build_wraps_state_in_arc() {
        let state = state(ServerHandle::default()).build();
        assert!(!*state.server.running.read());
    }

    #[test]
    fn stop_updates_the_stop_time_on_every_call() {
        let handle = ServerHandle::default();

        handle.stop(false);
        let first = *handle.stop_time.read();
        assert!(first.is_some());

        handle.stop(true);
        let second = *handle.stop_time.read();
        assert!(second >= first);
    }

    #[test]
    fn global_state_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<ServerHandle>();
        assert_send_sync::<GlobalState>();
        assert_send_sync::<Arc<GlobalState>>();
    }

    #[tokio::test]
    async fn start_and_stop_update_the_server_state() {
        use axum::{Router, routing::get, serve};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let app = Router::new().route("/", get(|| async { "ok" }));

        let handle = Arc::new(ServerHandle::default());
        let server = serve(listener, app).with_graceful_shutdown(handle.shutdown_signal());
        let runner = handle.clone();
        let task = tokio::spawn(async move { runner.start(server).await });

        // Wait for `start` to record the handle and timestamp.
        for _ in 0..10_000 {
            if *handle.running.read() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(*handle.running.read());
        let start_time = *handle.start_time.read();
        assert!(start_time > DateTime::<Utc>::default());

        handle.stop(true);
        task.await.unwrap().unwrap();

        assert!(!*handle.running.read());
        assert!(*handle.start_time.read() == start_time);
        assert!(handle.stop_time.read().is_some());
    }

    #[tokio::test]
    async fn forced_stop_ends_start_without_shutdown_signal() {
        use axum::{Router, routing::get, serve};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let app = Router::new().route("/", get(|| async { "ok" }));

        let handle = Arc::new(ServerHandle::default());
        let server = serve(listener, app);
        let runner = handle.clone();
        let task = tokio::spawn(async move { runner.start(server).await });

        for _ in 0..10_000 {
            if *handle.running.read() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(*handle.running.read());

        handle.stop(false);
        task.await.unwrap().unwrap();
        assert!(!*handle.running.read());
    }

    #[cfg(feature = "config")]
    #[test]
    fn default_state_has_config() {
        let state = GlobalState::default();
        let _: &crate::config::Config = &state.config;
    }

    #[tokio::test]
    async fn app_bind_and_start_with_graceful_shutdown() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let state = GlobalState::default().build();
        let router = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
        let app = App::new(router, state.clone());

        let server = app.bind("127.0.0.1:0").await.expect("bind");
        let addr = server.local_addr().expect("local addr");
        let task = tokio::spawn(server.start());

        for _ in 0..10_000 {
            if *state.server.running.read() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(*state.server.running.read());

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.contains("200 OK"), "{response}");
        assert!(response.ends_with("ok"), "{response}");

        state.server.stop(true);
        task.await.unwrap().unwrap();
        assert!(!*state.server.running.read());
        assert!(state.server.stop_time.read().is_some());
    }

    #[tokio::test]
    async fn app_ctrl_c_is_disabled_by_default_and_propagates() {
        let state = GlobalState::default().build();
        let router = axum::Router::new();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = App::new(router.clone(), state.clone()).serve(listener);
        assert!(!server.ctrl_c);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = App::new(router, state).with_ctrl_c(true).serve(listener);
        assert!(server.ctrl_c);
    }
}
