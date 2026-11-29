//! Plugin → host calls: the `run.*`, `records.*`, `file.*`, `view.*`
//! and service methods of a run, routed to its [`RunContext`] by the id
//! they carry.
use lovelycarve_plugin::protocol::{
    self, method, BlobPut, EmitBatch, FileHandleId, FileRead, FileReadv, LeaseId, RunProgress,
    RunWarn, ViewFind, ViewList, ViewPath,
};

use super::*;

/// Serves one plugin → host call on a blocking worker.
pub(super) fn dispatch_host_request(
    name: &str,
    params: Value,
    services: &HostRpcServices,
) -> Result<Value> {
    match name {
        method::RUN_EMIT => {
            let batch: EmitBatch = decode(params)?;
            encode(&services.run(&batch.run_id)?.emit(batch)?)
        }
        method::RUN_WARN => {
            let warning: RunWarn = decode(params)?;
            services.run(&warning.run_id)?.warn(warning)?;
            Ok(Value::Nil)
        }
        method::RUN_PROGRESS => {
            let progress: RunProgress = decode(params)?;
            services.run(&progress.run_id)?.progress(progress)?;
            Ok(Value::Nil)
        }
        method::RUN_BLOB => {
            let put: BlobPut = decode(params)?;
            encode(&services.run(&put.run_id)?.blob(put)?)
        }
        method::RECORDS_READ => {
            let request: protocol::RecordsRead = decode(params)?;
            encode(&services.run(&request.run_id)?.records_read(&request)?)
        }
        name if lovelycarve_plugin::services::wire::service_of(name).is_some() => {
            let id = crate::core::extensions::plugin::run_context::services::route(&params)
                .ok_or_else(|| invalid_params("a service call names a handle, a view or a file"))?;
            services.run(&id)?.service(name, params)
        }
        method::FILE_READ => {
            let read: FileRead = decode(params)?;
            Ok(Value::Binary(services.run(&read.file_id)?.read(&read)?))
        }
        method::FILE_READV => {
            let read: FileReadv = decode(params)?;
            Ok(Value::Array(
                services
                    .run(&read.file_id)?
                    .readv(&read)?
                    .into_iter()
                    .map(Value::Binary)
                    .collect(),
            ))
        }
        method::FILE_MATERIALIZE => {
            let handle: FileHandleId = decode(params)?;
            encode(
                &services
                    .run(&handle.file_id)?
                    .materialize(&handle.file_id)?,
            )
        }
        method::FILE_RELEASE => {
            let lease: LeaseId = decode(params)?;
            services.run(&lease.lease_id)?.release(&lease.lease_id)?;
            Ok(Value::Nil)
        }
        method::VIEW_STAT => {
            let request: ViewPath = decode(params)?;
            encode(&services.run(&request.view_id)?.view_stat(&request)?)
        }
        method::VIEW_LIST => {
            let request: ViewList = decode(params)?;
            encode(&services.run(&request.view_id)?.view_list(&request)?)
        }
        method::VIEW_OPEN => {
            let request: ViewPath = decode(params)?;
            encode(&services.run(&request.view_id)?.view_open(&request)?)
        }
        method::VIEW_FIND => {
            let request: ViewFind = decode(params)?;
            encode(&services.run(&request.view_id)?.view_find(&request)?)
        }
        _ => Err(PluginError::Rpc {
            code: "METHOD_NOT_FOUND".to_owned(),
            message: format!("host method {name} is not available"),
        }),
    }
}

fn decode<T: for<'de> serde::Deserialize<'de>>(params: Value) -> Result<T> {
    protocol::from_value(params).map_err(|error| PluginError::Rpc {
        code: "INVALID_PARAMS".to_owned(),
        message: error.message,
    })
}

fn encode<T: serde::Serialize>(payload: &T) -> Result<Value> {
    protocol::to_value(payload).map_err(|error| PluginError::Rpc {
        code: "HOST_ERROR".to_owned(),
        message: error.message,
    })
}

fn invalid_params(message: &str) -> PluginError {
    PluginError::Rpc {
        code: "INVALID_PARAMS".to_owned(),
        message: message.to_owned(),
    }
}

pub(super) fn plugin_error_to_rpc(error: PluginError) -> RpcError {
    match error {
        PluginError::Rpc { code, message } => RpcError::new(code, message),
        PluginError::ResourceLimit(message) => RpcError::new("RESOURCE_LIMIT", message),
        error => RpcError::new("HOST_ERROR", error.to_string()),
    }
}
