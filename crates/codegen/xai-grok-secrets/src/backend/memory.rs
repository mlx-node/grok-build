use parking_lot::Mutex;

use super::Backend;
use crate::error::Result;
use crate::lock::StoreLock;
use crate::model::Credentials;
use crate::select::StoreKind;

/// Process memory only; selected by `MLX_AGENT_CREDENTIALS_STORE=memory` for tests.
#[derive(Debug, Default)]
pub(crate) struct MemoryBackend {
    document: Mutex<Credentials>,
}

impl Backend for MemoryBackend {
    fn kind(&self) -> StoreKind {
        StoreKind::Memory
    }

    fn read(&self) -> Result<Credentials> {
        Ok(self.document.lock().clone())
    }

    fn write(&self, credentials: &Credentials, _lock: &StoreLock) -> Result<()> {
        *self.document.lock() = credentials.clone();
        Ok(())
    }
}
