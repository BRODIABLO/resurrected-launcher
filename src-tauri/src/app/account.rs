//! Project account commands (#327). They take nothing from the frontend and
//! return only [`AccountStatus`] and [`AlphaAccess`]: never a token, code or URL.

use std::sync::Arc;

use tauri::State;

use crate::account::{Account, AccountStatus};
use crate::contract::{ErrorCode, LauncherError, Versioned};

/// Runs `f` off the async runtime: sign-in waits on the browser and the network.
async fn blocking<T: Send + 'static>(
    account: &Arc<Account>,
    f: impl FnOnce(&Account) -> Result<T, LauncherError> + Send + 'static,
) -> Result<Versioned<T>, LauncherError> {
    let account = Arc::clone(account);
    tauri::async_runtime::spawn_blocking(move || f(&account))
        .await
        .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))?
        .map(Versioned::new)
}

/// `get_account_status`: local only, no network.
#[tauri::command]
pub fn get_account_status(account: State<'_, Arc<Account>>) -> Versioned<AccountStatus> {
    Versioned::new(account.status())
}

/// `sign_in`: opens Discord in the system browser and resolves when sign-in
/// finishes, is declined or cancelled (`cancelled`), or times out (`cancelled`).
#[tauri::command]
pub async fn sign_in(
    account: State<'_, Arc<Account>>,
) -> Result<Versioned<AccountStatus>, LauncherError> {
    blocking(&account, Account::sign_in).await
}

/// `cancel_sign_in`: ends an open sign-in; `false` when none is open.
#[tauri::command]
pub fn cancel_sign_in(account: State<'_, Arc<Account>>) -> Versioned<bool> {
    Versioned::new(account.cancel_sign_in())
}

/// `sign_out`: forgets this device's session; other devices stay signed in.
#[tauri::command]
pub async fn sign_out(
    account: State<'_, Arc<Account>>,
) -> Result<Versioned<AccountStatus>, LauncherError> {
    blocking(&account, Account::sign_out).await
}
