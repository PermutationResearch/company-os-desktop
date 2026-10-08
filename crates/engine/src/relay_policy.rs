//! What the edge device relay may call.
//!
//! [`EngineCore::start_host_relay`](crate::EngineCore::start_host_relay) serves
//! this engine to the person's other devices through the edge. The edge
//! authenticates the account, not the device's intent. A compromised edge or
//! a stolen edge session therefore must not reach the two surfaces that act
//! as the person on this machine:
//!
//! - **Company OS** (`CompanySurfacesRpc`, `CompanyExtensionsRpc`): these carry the
//!   person's bearer and principal to the company, and they include approval
//!   and trust decisions.
//! - **Terminals and project actions**: these are an interactive shell on this
//!   computer.
//!
//! Both stay available to the local UI.

use std::sync::Arc;

use async_trait::async_trait;
use zeron_rpc::{RpcError, RpcReply, RpcService, methods};

use crate::company_extensions::CompanyExtensionsRpc;
use crate::company_surfaces::CompanySurfacesRpc;

/// Methods the relay refuses before they reach the engine.
pub fn relay_refuses(method: &str) -> bool {
    CompanySurfacesRpc::handles(method)
        || CompanyExtensionsRpc::handles(method)
        || matches!(
            method,
            methods::OPEN_TERMINAL
                | methods::SUBSCRIBE_TERMINAL
                | methods::WRITE_TERMINAL
                | methods::RESIZE_TERMINAL
                | methods::CLOSE_TERMINAL
                | methods::RUN_PROJECT_ACTION
        )
}

/// The engine as relay clients see it.
pub(crate) struct RelayRpc {
    pub(crate) inner: Arc<dyn RpcService>,
}

#[async_trait]
impl RpcService for RelayRpc {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        if relay_refuses(method) {
            return Err(RpcError::Failed(format!(
                "{method} is only available on this computer, not through the device relay"
            )));
        }
        self.inner.handle(method, params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    #[async_trait]
    impl RpcService for Recorder {
        async fn handle(
            &self,
            method: &str,
            _params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            self.0.lock().unwrap().push(method.to_owned());
            RpcReply::value(&serde_json::json!({ "ok": true }))
        }
    }

    #[tokio::test]
    async fn relay_refuses_company_os_and_terminals_and_serves_the_rest() {
        let recorder = Arc::new(Recorder::default());
        let relay = RelayRpc {
            inner: recorder.clone(),
        };
        for method in [
            methods::OPEN_TERMINAL,
            methods::WRITE_TERMINAL,
            methods::RUN_PROJECT_ACTION,
            methods::DECIDE_COMPANY_WORKFLOW_APPROVAL,
            methods::READ_COMPANY_FIRST_RUN,
            methods::TRANSITION_COMPANY_EXTENSION,
        ] {
            let error = relay
                .handle(method, serde_json::json!({}))
                .await
                .err()
                .unwrap_or_else(|| panic!("{method} was served over the relay"));
            assert!(error.to_string().contains("not through the device relay"), "{error}");
        }
        assert!(recorder.0.lock().unwrap().is_empty(), "a refused call reached the engine");

        relay
            .handle(methods::QUEUE_COMMAND, serde_json::json!({}))
            .await
            .expect("ordinary session traffic still crosses the relay");
        assert_eq!(*recorder.0.lock().unwrap(), vec![methods::QUEUE_COMMAND]);
    }
}
