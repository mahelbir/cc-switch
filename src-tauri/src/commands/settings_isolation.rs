use std::str::FromStr;

use tauri::State;

use super::run_db_task;
use crate::app_config::AppType;
use crate::error::AppError;
use crate::services::provider::settings_isolation;
use crate::store::AppState;

#[tauri::command]
pub async fn get_settings_isolation_apps() -> Result<Vec<String>, AppError> {
    Ok(settings_isolation::enabled_apps())
}

#[tauri::command]
pub async fn set_settings_isolation_enabled(
    app: String,
    enabled: bool,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let app_type = AppType::from_str(&app)?;
    run_db_task(&state, move |state| {
        settings_isolation::set_enabled(state, &app_type, enabled)
    })
    .await
}
