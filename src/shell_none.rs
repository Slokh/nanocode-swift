use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use nanocode_process_contracts::{
    ExecCommand, ExecCommandResult, ForegroundCommand, ForegroundExecutor, ForegroundOutput,
    ProcessFuture, ShellExecutor, WriteStdin, effective_token_limit, redact_and_limit,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct Ran {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub truncated: bool,
}

pub struct Shell;

impl Shell {
    pub fn new(_cwd: PathBuf, _cache: PathBuf, _sources: PathBuf) -> Self {
        Self
    }

    pub async fn run(
        &self,
        _script: &str,
        _cwd: Option<&Path>,
        _stdin: Option<&str>,
        _timeout_ms: Option<u64>,
    ) -> Result<Ran, String> {
        Err("this build has no simulated shell".to_owned())
    }

    pub fn stop(&self) {}
}

pub struct Simulated(pub Arc<Shell>);

impl ForegroundExecutor for Simulated {
    fn execute<'a>(
        &'a self,
        command: ForegroundCommand<'a>,
    ) -> ProcessFuture<'a, Result<ForegroundOutput, String>> {
        Box::pin(async move {
            let timeout = u64::try_from(command.timeout.as_millis()).unwrap_or(u64::MAX);
            let ran = self
                .0
                .run(
                    command.command,
                    Some(command.workspace),
                    None,
                    Some(timeout),
                )
                .await?;
            let (stdout, stdout_cut) = redact_and_limit(ran.stdout, &[], command.max_stdout);
            let (stderr, stderr_cut) = redact_and_limit(ran.stderr, &[], command.max_stderr);
            Ok(ForegroundOutput {
                stdout,
                stderr,
                exit_code: ran.exit_code,
                truncated: ran.truncated || stdout_cut || stderr_cut,
            })
        })
    }
}

impl ShellExecutor for Simulated {
    fn execute<'a>(
        &'a self,
        command: ExecCommand,
        workspace: &'a Path,
    ) -> ProcessFuture<'a, ExecCommandResult> {
        Box::pin(async move {
            let started = Instant::now();
            let cwd = command.workdir.as_deref().map_or_else(
                || workspace.to_path_buf(),
                |workdir| workspace.join(workdir),
            );
            match self.0.run(&command.script, Some(&cwd), None, None).await {
                Ok(ran) => {
                    let mut output = ran.stdout;
                    output.push_str(&ran.stderr);
                    let original = output.len().saturating_add(3) / 4;
                    let (output, _) = redact_and_limit(
                        output,
                        &[],
                        effective_token_limit(command.max_output_tokens),
                    );
                    ExecCommandResult {
                        error: None,
                        chunk_id: None,
                        wall_time_seconds: started.elapsed().as_secs_f64(),
                        exit_code: Some(ran.exit_code),
                        session_id: None,
                        original_token_count: Some(original),
                        output,
                        time_left_seconds: None,
                    }
                }
                Err(error) => ExecCommandResult::failed(started.elapsed(), error),
            }
        })
    }

    fn write_stdin(&self, request: WriteStdin) -> ProcessFuture<'_, ExecCommandResult> {
        Box::pin(async move {
            ExecCommandResult::failed(
                Duration::ZERO,
                format!(
                    "session {} is not running: this host's commands finish before exec_command returns",
                    request.session_id
                ),
            )
        })
    }

    fn terminate_all(&self) -> ProcessFuture<'_, ()> {
        Box::pin(async {})
    }
}
