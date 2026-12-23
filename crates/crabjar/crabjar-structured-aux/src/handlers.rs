//! Handler methods for each auxiliary task type.
//!
//! Each handler extracts its arguments, then delegates to either
//! [`StructuredAuxPlugin::decide_from_criteria`] (criteria-file-driven) or
//! [`StructuredAuxPlugin::decide_dynamic`] (call-time options). Both dispatch
//! on the configured protocol: native `/v1/systemone` for decision-only models
//! (e.g. Kev-9B), chat completions otherwise.

use crate::plugin::StructuredAuxPlugin;
use crabjar_plugin::ToolResult;

/// Escape a string for JSON embedding.
fn escaped_json(s: &str) -> String {
    serde_json::to_string(&s).unwrap_or_default()
}

/// Strip surrounding brackets from a chat-model answer (`[option]` → `option`).
fn clean_answer(s: &str) -> String {
    s.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string()
}

impl StructuredAuxPlugin {
    /// Handle approval task using structured criteria.
    pub async fn handle_approval(
        &self,
        args: serde_json::Value,
    ) -> Result<ToolResult, crabjar_plugin::PluginError> {
        let request = args.get("request").and_then(|v| v.as_str()).unwrap_or("");
        let policy = args.get("policy").and_then(|v| v.as_str()).unwrap_or("");

        let context = serde_json::json!({
            "request": request,
            "policy": policy
        });

        let result = self
            .decide_from_criteria("approval-decision", context)
            .await?;
        let verdict = clean_answer(
            result
                .get("answer")
                .and_then(|v| v.as_str())
                .unwrap_or("needs_review"),
        );

        Ok(ToolResult {
            stdout: format!("{{\"verdict\":\"{}\"}}", verdict),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: None,
        })
    }

    /// Handle MCP tool selection task.
    pub async fn handle_mcp(
        &self,
        args: serde_json::Value,
    ) -> Result<ToolResult, crabjar_plugin::PluginError> {
        let request = args.get("request").and_then(|v| v.as_str()).unwrap_or("");

        // Parse available tools into (name, optional description) options.
        let mut options: Vec<(String, Option<String>)> = vec![];
        if let Some(tool_list) = args.get("tools").and_then(|v| v.as_array()) {
            for tool in tool_list {
                if let Some(name) = tool.get("name").and_then(|n| n.as_str()) {
                    let desc = tool
                        .get("description")
                        .and_then(|d| d.as_str())
                        .map(|s| s.to_string());
                    options.push((name.to_string(), desc));
                }
            }
        }

        let state = serde_json::json!({
            "request": request,
            "available_tools": args.get("tools")
        });

        let result = self
            .decide_dynamic(
                "tool",
                "Select which tool best fulfills the request.",
                state,
                &options,
            )
            .await?;
        let tool = clean_answer(result.get("answer").and_then(|v| v.as_str()).unwrap_or(""));

        Ok(ToolResult {
            stdout: format!("{{\"tool\":\"{}\"}}", tool),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: None,
        })
    }

    /// Handle risk assessment task using structured criteria.
    pub async fn handle_risk(
        &self,
        args: serde_json::Value,
    ) -> Result<ToolResult, crabjar_plugin::PluginError> {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let context = args.get("context").and_then(|v| v.as_str()).unwrap_or("");

        let decision_context = serde_json::json!({
            "action": action,
            "context": context
        });

        let result = self
            .decide_from_criteria("risk-assessment", decision_context)
            .await?;
        let risk = clean_answer(
            result
                .get("answer")
                .and_then(|v| v.as_str())
                .unwrap_or("medium"),
        );

        Ok(ToolResult {
            stdout: format!("{{\"risk_level\":\"{}\"}}", risk),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: None,
        })
    }

    /// Handle priority ranking task.
    pub async fn handle_priority(
        &self,
        args: serde_json::Value,
    ) -> Result<ToolResult, crabjar_plugin::PluginError> {
        let tasks_value = args.get("tasks");
        let mut options: Vec<(String, Option<String>)> = vec![];

        if let Some(task_list) = tasks_value.and_then(|v| v.as_array()) {
            for task in task_list {
                if let Some(name) = task.get("name").and_then(|n| n.as_str()) {
                    let desc = task
                        .get("description")
                        .and_then(|d| d.as_str())
                        .map(|s| s.to_string());
                    options.push((name.to_string(), desc));
                }
            }
        }

        let state = serde_json::json!({
            "tasks": tasks_value,
            "instruction": "Select the highest priority task"
        });

        let result = self
            .decide_dynamic(
                "highest_priority",
                "Select the highest priority task to handle first.",
                state,
                &options,
            )
            .await?;
        let priority = clean_answer(result.get("answer").and_then(|v| v.as_str()).unwrap_or(""));

        Ok(ToolResult {
            stdout: format!("{{\"highest_priority\":\"{}\"}}", priority),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: None,
        })
    }

    /// Handle retry decision task using structured criteria.
    pub async fn handle_retry(
        &self,
        args: serde_json::Value,
    ) -> Result<ToolResult, crabjar_plugin::PluginError> {
        let error = args.get("error").and_then(|v| v.as_str()).unwrap_or("");
        let attempts = args.get("attempts").and_then(|v| v.as_i64()).unwrap_or(0);

        let decision_context = serde_json::json!({
            "error": error,
            "attempts_made": attempts
        });

        let result = self
            .decide_from_criteria("retry-decision", decision_context)
            .await?;
        let decision = clean_answer(
            result
                .get("answer")
                .and_then(|v| v.as_str())
                .unwrap_or("give_up"),
        );

        Ok(ToolResult {
            stdout: format!("{{\"decision\":\"{}\"}}", decision),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: None,
        })
    }

    /// Handle resource allocation task.
    pub async fn handle_resource(
        &self,
        args: serde_json::Value,
    ) -> Result<ToolResult, crabjar_plugin::PluginError> {
        let request = args.get("request").and_then(|v| v.as_str()).unwrap_or("");

        let mut options: Vec<(String, Option<String>)> = vec![];
        if let Some(resource_list) = args.get("resources").and_then(|v| v.as_array()) {
            for resource in resource_list {
                if let Some(name) = resource.get("name").and_then(|n| n.as_str()) {
                    let desc = resource
                        .get("description")
                        .and_then(|d| d.as_str())
                        .map(|s| s.to_string());
                    options.push((name.to_string(), desc));
                }
            }
        }

        let state = serde_json::json!({
            "request": request,
            "available_resources": args.get("resources")
        });

        let result = self
            .decide_dynamic(
                "resource",
                "Select which resource should handle this request.",
                state,
                &options,
            )
            .await?;
        let resource = clean_answer(result.get("answer").and_then(|v| v.as_str()).unwrap_or(""));

        Ok(ToolResult {
            stdout: format!("{{\"resource\":\"{}\"}}", resource),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: None,
        })
    }

    /// Handle compression task.
    ///
    /// Chat-completions only: compression requires text generation, which
    /// decision-only models (Kev-9B via /v1/systemone) cannot perform.
    pub async fn handle_compression(
        &self,
        args: serde_json::Value,
    ) -> Result<ToolResult, crabjar_plugin::PluginError> {
        if self.use_systemone {
            return Err(crabjar_plugin::PluginError::Execution {
                name: self.name.clone(),
                reason: "compression requires text generation; not supported by decision-only models (systemone protocol)".to_string(),
            });
        }

        let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");

        // Compression uses a different approach — summarize the text into a compact form.
        let questions = vec![serde_json::json!({
            "name": "compressed",
            "options": []
        })];

        let state = serde_json::json!({
            "text_to_compress": text,
            "instruction": "Compress this context into a compact summary preserving key facts."
        });

        let result = self.make_decision_call(state, questions, None).await?;

        // Extract the compressed text from the answer field.
        let compressed = result.get("answer").and_then(|v| v.as_str()).unwrap_or("");

        Ok(ToolResult {
            stdout: format!("{{\"compressed\":{}}}", escaped_json(compressed)),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: None,
        })
    }
}
