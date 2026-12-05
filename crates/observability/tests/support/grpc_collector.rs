//! In-process OTLP/gRPC collector on `127.0.0.1:0` that records every export as text.
//!
//! Include it with `#[path = "support/grpc_collector.rs"] mod grpc_collector;`.

use std::{
    fmt::{Debug, Write},
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use opentelemetry_proto::tonic::collector::{
    logs::v1::{
        ExportLogsServiceRequest, ExportLogsServiceResponse,
        logs_service_server::{LogsService, LogsServiceServer},
    },
    metrics::v1::{
        ExportMetricsServiceRequest, ExportMetricsServiceResponse,
        metrics_service_server::{MetricsService, MetricsServiceServer},
    },
    trace::v1::{
        ExportTraceServiceRequest, ExportTraceServiceResponse,
        trace_service_server::{TraceService, TraceServiceServer},
    },
};
use tonic::{
    Request, Response, Status,
    metadata::KeyAndValueRef,
    transport::{Server, ServerTlsConfig, server::TcpIncoming},
};

// Each generated server type has its own `accept_compressed`, with no trait in common. Without
// it, a compressed export fails before the recorder sees it.
macro_rules! accept_codecs {
    ($server:expr) => {{
        let server = $server;
        #[cfg(feature = "gzip")]
        let server = server.accept_compressed(tonic::codec::CompressionEncoding::Gzip);
        #[cfg(feature = "zstd")]
        let server = server.accept_compressed(tonic::codec::CompressionEncoding::Zstd);
        server
    }};
}

/// Handle to a running mock; it serves until the test process exits.
pub struct GrpcCollector {
    received: Arc<Mutex<String>>,
}

/// Start the mock on its own runtime in a std thread and return its endpoint and a handle.
/// With `tls`, it serves gRPC over TLS (`https://127.0.0.1:<port>`); without, plain gRPC
/// (`http://127.0.0.1:<port>`). The calling thread gets no runtime. It answers the first
/// `failures` exports with `Unavailable` and accepts every export after them.
pub fn start(tls: Option<ServerTlsConfig>, failures: usize) -> (String, GrpcCollector) {
    let scheme = if tls.is_some() { "https" } else { "http" };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("start the mock collector runtime");
    let incoming = {
        let _entered = runtime.enter();
        TcpIncoming::bind("127.0.0.1:0".parse().expect("loopback address"))
            .expect("bind the mock collector")
    };
    let endpoint = format!(
        "{scheme}://{}",
        incoming.local_addr().expect("mock collector address")
    );
    let received = Arc::new(Mutex::new(String::new()));

    let recorder = Recorder {
        received: Arc::clone(&received),
        failures: Arc::new(Mutex::new(failures)),
    };
    thread::spawn(move || {
        let mut server = Server::builder();
        if let Some(tls) = tls {
            server = server.tls_config(tls).expect("mock collector TLS config");
        }
        let server = server
            .add_service(accept_codecs!(TraceServiceServer::new(recorder.clone())))
            .add_service(accept_codecs!(LogsServiceServer::new(recorder.clone())))
            .add_service(accept_codecs!(MetricsServiceServer::new(recorder)))
            .serve_with_incoming(incoming);
        runtime.block_on(server).expect("mock collector serves");
    });

    (endpoint, GrpcCollector { received })
}

impl GrpcCollector {
    /// Every export so far, rejected ones included: its ASCII metadata as `key: value` lines,
    /// then the request in `Debug` form, which spells out span names, log bodies, and
    /// metric names.
    pub fn received_text(&self) -> String {
        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[derive(Clone)]
struct Recorder {
    received: Arc<Mutex<String>>,
    failures: Arc<Mutex<usize>>,
}

impl Recorder {
    /// Records the export, then answers `Unavailable` while failures are left.
    fn record<T: Debug>(&self, request: &Request<T>) -> Result<(), Status> {
        let mut text = String::new();
        for entry in request.metadata().iter() {
            if let KeyAndValueRef::Ascii(key, value) = entry {
                let value = value.to_str().unwrap_or("<not ascii>");
                let _ = writeln!(text, "{key}: {value}");
            }
        }
        let _ = writeln!(text, "{:?}", request.get_ref());

        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_str(&text);

        let mut left = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        if *left > 0 {
            *left -= 1;
            return Err(Status::unavailable("mock collector is failing on purpose"));
        }
        Ok(())
    }
}

#[tonic::async_trait]
impl TraceService for Recorder {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        self.record(&request)?;
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl LogsService for Recorder {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        self.record(&request)?;
        Ok(Response::new(ExportLogsServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl MetricsService for Recorder {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        self.record(&request)?;
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}
