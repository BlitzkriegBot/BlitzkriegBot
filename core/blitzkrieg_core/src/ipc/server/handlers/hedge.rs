use super::prelude::*;
use crate::schema::*;
use crate::service::HedgeConfig;

pub(crate) async fn handle_hedge(
    method: &str,
    core: &Arc<AsyncMutex<Core>>,
    params: Value,
) -> Result<Value, (i32, String, Option<ErrorData>)> {
    match method {
        method::HEDGE_CONFIG_GET => {
            let c = core.lock().await;
            serde_json::to_value(c.hedge_config()).map_err(|e| {
                (
                    Failure::APPLICATION,
                    format!("serialize hedge config: {e}"),
                    None,
                )
            })
        }
        method::HEDGE_CONFIG_SET => {
            let cfg: HedgeConfig = match serde_json::from_value(params) {
                Ok(p) => p,
                Err(e) => {
                    return Err((
                        Failure::PARSE_ERROR,
                        format!("invalid hedge.config.set params: {e}"),
                        None,
                    ));
                }
            };
            let mut c = core.lock().await;
            c.set_hedge_config(cfg)
                .map_err(|e| (Failure::APPLICATION, e.to_string(), None))?;
            serde_json::to_value(c.hedge_config()).map_err(|e| {
                (
                    Failure::APPLICATION,
                    format!("serialize hedge config: {e}"),
                    None,
                )
            })
        }
        method::HEDGE_STATUS => {
            let c = core.lock().await;
            serde_json::to_value(c.hedge_status()).map_err(|e| {
                (
                    Failure::APPLICATION,
                    format!("serialize hedge status: {e}"),
                    None,
                )
            })
        }
        _ => Err((
            Failure::METHOD_NOT_FOUND,
            format!("unknown hedge method: {method}"),
            None,
        )),
    }
}
