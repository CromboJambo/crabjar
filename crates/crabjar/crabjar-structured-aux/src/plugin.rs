//! StructuredAuxPlugin — bounded JEV decision-making via OpenRouter.

use crabjar_plugin::{Plugin, PluginError};
use reqwest::Client;
use std::env;
use std::fs;

/// OpenRouter JEV endpoint base URL.
const OPENROUTER_JEV_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// The structured-aux provider name used in crabjar's auxiliary task routing.
const PROVIDER_NAME: &str = "structured-aux";

/// Default JEV decision model from OpenRouter.
const DEFAULT_JEV_MODEL: &str = "~typesafe/jev-latest";

/// Structured auxiliary decision plugin.
pub struct StructuredAuxPlugin {
    pub(crate) name: String,
    pub(crate) version: String,
    client: Client,
    api_key: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    criteria_path: String,
    /// When true, use the native `/v1/systemone` decision protocol instead of
    /// chat completions. Required for decision-only models (e.g. Kev-9B) that
    /// reject `/v1/chat/completions` with HTTP 501.
    pub(crate) use_systemone: bool,
}

impl StructuredAuxPlugin {
    pub fn new(api_key: Option<String>) -> Self {
        Self::with_config(None, None, api_key)
    }

    /// Create a plugin configured for a decision-only model speaking the native
    /// `/v1/systemone` protocol (e.g. Kev-9B on jambo:34159). No API key needed
    /// for local llama-server instances.
    pub fn with_systemone(base_url: String, model: Option<String>) -> Self {
        let mut plugin = Self::with_config(Some(base_url), model, None);
        plugin.use_systemone = true;
        plugin
    }

    /// Create with explicit configuration.
    pub fn with_config(
        base_url: Option<String>,
        model: Option<String>,
        api_key: Option<String>,
    ) -> Self {
        // Determine criteria path from environment, then relative paths.
        let criteria_path = env::var("STRUCTURED_AUX_CRITERIA_PATH")
            .or_else(|_| {
                env::current_dir().map(|p| p.join("specs/criteria").to_string_lossy().to_string())
            })
            .expect("STRUCTURED_AUX_CRITERIA_PATH must be set or run from repo root");

        Self {
            name: PROVIDER_NAME.to_string(),
            version: "0.1.0".to_string(),
            client: Client::new(),
            api_key,
            base_url,
            model,
            criteria_path,
            use_systemone: false,
        }
    }

    /// Load a criteria file by decision type name.
    pub(crate) fn load_criteria(
        &self,
        decision_type: &str,
    ) -> Result<serde_json::Value, crabjar_plugin::PluginError> {
        let path = format!("{}/{}.json", self.criteria_path, decision_type);
        match fs::read_to_string(&path) {
            Ok(content) => serde_json::from_str(&content).map_err(|e| PluginError::Execution {
                name: self.name.clone(),
                reason: format!("Failed to parse criteria {}: {}", path, e),
            }),
            Err(e) => Err(PluginError::Execution {
                name: self.name.clone(),
                reason: format!("Failed to read criteria file {}: {}", path, e),
            }),
        }
    }

    /// Build a structured prompt from criteria and context.
    pub(crate) fn build_structured_prompt(
        &self,
        criteria: &serde_json::Value,
        context: serde_json::Value,
    ) -> String {
        let mut prompt = String::new();

        // Add decision description if available.
        if let Some(description) = criteria.get("description").and_then(|v| v.as_str()) {
            prompt.push_str(&format!("Decision: {}\n\n", description));
        }

        // Add evaluation factors as guidance.
        if let Some(factors) = criteria
            .get("evaluation_factors")
            .and_then(|v| v.as_array())
        {
            prompt.push_str("Consider these factors:\n");
            for (i, factor) in factors.iter().enumerate() {
                if let Some(factor_str) = factor.as_str() {
                    prompt.push_str(&format!("{}. {}\n", i + 1, factor_str));
                }
            }
            prompt.push('\n');
        }

        // Add the context/state.
        prompt.push_str("Context:\n");
        for (key, value) in context.as_object().unwrap_or(&serde_json::Map::new()) {
            if let Some(val_str) = value.as_str() {
                prompt.push_str(&format!("  {}: {}\n", key, val_str));
            } else {
                prompt.push_str(&format!("  {}: {}\n", key, value));
            }
        }
        prompt.push('\n');

        // Add options.
        if let Some(options) = criteria.get("options").and_then(|v| v.as_array()) {
            prompt.push_str("Available options:\n");
            for option in options.iter() {
                if let (Some(id), Some(desc)) = (
                    option.get("id").and_then(|v| v.as_str()),
                    option.get("description").and_then(|v| v.as_str()),
                ) {
                    prompt.push_str(&format!("[{}] {}\n", id, desc));
                }
            }
        }

        // Final instruction.
        prompt.push_str("\nSelect the most appropriate option by its ID.");

        prompt
    }

    /// Get the configured base URL, falling back to OpenRouter.
    fn get_base_url(&self) -> String {
        match &self.base_url {
            Some(url) => url.clone(),
            None => OPENROUTER_JEV_BASE_URL.to_string(),
        }
    }

    /// Get the configured model name, falling back to default JEV model.
    fn get_model(&self) -> String {
        match &self.model {
            Some(model) => model.clone(),
            None => DEFAULT_JEV_MODEL.to_string(),
        }
    }

    /// Get the OpenRouter API key from environment or config.
    pub(crate) fn get_api_key(&self) -> Result<String, crabjar_plugin::PluginError> {
        if let Some(key) = &self.api_key {
            return Ok(key.clone());
        }
        match env::var("OPENROUTER_API_KEY") {
            Ok(key) => Ok(key),
            Err(_) => Err(PluginError::Execution {
                name: self.name.clone(),
                reason: "OPENROUTER_API_KEY not set".to_string(),
            }),
        }
    }

    // -----------------------------------------------------------------------
    // Native /v1/systemone protocol (decision-only models, e.g. Kev-9B)
    // -----------------------------------------------------------------------

    /// Build a systemone `questions` object from a criteria file.
    ///
    /// Maps the criteria's options array to the `criteria` map (option id →
    /// description) and folds the description + evaluation factors into the
    /// question instructions, per the server-decision.cpp request schema:
    /// top-level `state` + `questions` object keyed by id, each question with
    /// `type: "choice"`, `instructions`, and `criteria`.
    pub(crate) fn systemone_questions_from_criteria(
        &self,
        criteria: &serde_json::Value,
    ) -> serde_json::Value {
        let description = criteria
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("Choose the most appropriate option.");

        let mut instructions = format!("{}\n\nConsider these factors:\n", description);
        if let Some(factors) = criteria
            .get("evaluation_factors")
            .and_then(|v| v.as_array())
        {
            for factor in factors.iter().filter_map(|v| v.as_str()) {
                instructions.push_str(&format!("- {}\n", factor));
            }
        }

        let mut criteria_map = serde_json::Map::new();
        if let Some(options) = criteria.get("options").and_then(|v| v.as_array()) {
            for option in options {
                if let (Some(id), Some(desc)) = (
                    option.get("id").and_then(|v| v.as_str()),
                    option.get("description").and_then(|v| v.as_str()),
                ) {
                    criteria_map
                        .insert(id.to_string(), serde_json::Value::String(desc.to_string()));
                }
            }
        }

        let mut questions = serde_json::Map::new();
        questions.insert(
            "decision".to_string(),
            serde_json::json!({
                "type": "choice",
                "instructions": instructions,
                "criteria": criteria_map,
            }),
        );
        serde_json::Value::Object(questions)
    }

    /// Build a systemone `questions` object from dynamic options
    /// (option key → optional description). Used by priority, resource, and
    /// MCP-selection handlers where the option set is provided at call time.
    pub(crate) fn systemone_questions_dynamic(
        &self,
        instructions: &str,
        options: &[(String, Option<String>)],
    ) -> serde_json::Value {
        let mut criteria_map = serde_json::Map::new();
        for (key, desc) in options {
            criteria_map.insert(
                key.clone(),
                serde_json::Value::String(desc.clone().unwrap_or_else(|| key.clone())),
            );
        }

        let mut questions = serde_json::Map::new();
        questions.insert(
            "decision".to_string(),
            serde_json::json!({
                "type": "choice",
                "instructions": instructions,
                "criteria": criteria_map,
            }),
        );
        serde_json::Value::Object(questions)
    }

    /// Make a native `/v1/systemone` decision call and normalize the response.
    ///
    /// Returns `{"answer": <choice>, "confidence": <f64>, "probabilities": {...}}`
    /// so handlers can treat both protocols uniformly via the `answer` field.
    pub async fn make_systemone_call(
        &self,
        state: serde_json::Value,
        questions: serde_json::Value,
    ) -> Result<serde_json::Value, PluginError> {
        let url = format!("{}/v1/systemone", self.get_base_url());

        let request = serde_json::json!({
            "state": state,
            "questions": questions,
        });

        let response = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .body(request.to_string())
            .send()
            .await
            .map_err(|e| PluginError::Execution {
                name: self.name.clone(),
                reason: format!("HTTP request failed: {}", e),
            })?;

        let status = response.status();
        let body = response.text().await.map_err(|e| PluginError::Execution {
            name: self.name.clone(),
            reason: format!("Failed to read response: {}", e),
        })?;

        if !status.is_success() {
            return Err(PluginError::Execution {
                name: self.name.clone(),
                reason: format!("systemone API error ({}): {}", status, body),
            });
        }

        let parsed: serde_json::Value =
            serde_json::from_str(&body).map_err(PluginError::Serialization)?;

        // Extract the scored answer for the "decision" question.
        let answer_obj = parsed
            .get("answers")
            .and_then(|a| a.get("decision"))
            .ok_or_else(|| PluginError::Execution {
                name: self.name.clone(),
                reason: format!("No 'decision' answer in systemone response: {}", body),
            })?;

        let choice = answer_obj
            .get("choice")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::Execution {
                name: self.name.clone(),
                reason: format!("No 'choice' field in systemone answer: {}", body),
            })?;

        Ok(serde_json::json!({
            "answer": choice,
            "confidence": answer_obj.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0),
            "probabilities": answer_obj.get("probabilities").cloned().unwrap_or_default(),
        }))
    }

    /// Execute a criteria-file-driven decision using whichever protocol is
    /// configured (systemone for decision-only models, chat completions otherwise).
    pub(crate) async fn decide_from_criteria(
        &self,
        criteria_name: &str,
        context: serde_json::Value,
    ) -> Result<serde_json::Value, PluginError> {
        let criteria = self.load_criteria(criteria_name)?;
        if self.use_systemone {
            let questions = self.systemone_questions_from_criteria(&criteria);
            self.make_systemone_call(context, questions).await
        } else {
            let prompt = self.build_structured_prompt(&criteria, context);
            self.make_decision_call(serde_json::json!({}), vec![], Some(&prompt))
                .await
        }
    }

    /// Execute a dynamic-options decision using whichever protocol is configured.
    /// `question_id` names the question on the chat-completions path; options
    /// are (key, optional description) pairs.
    pub(crate) async fn decide_dynamic(
        &self,
        question_id: &str,
        instructions: &str,
        state: serde_json::Value,
        options: &[(String, Option<String>)],
    ) -> Result<serde_json::Value, PluginError> {
        if self.use_systemone {
            let questions = self.systemone_questions_dynamic(instructions, options);
            self.make_systemone_call(state, questions).await
        } else {
            let names: Vec<String> = options.iter().map(|(k, _)| k.clone()).collect();
            let questions = vec![serde_json::json!({
                "name": question_id,
                "options": names,
            })];
            self.make_decision_call(state, questions, None).await
        }
    }

    /// Make a bounded JEV decision call.
    pub async fn make_decision_call(
        &self,
        state: serde_json::Value,
        questions: Vec<serde_json::Value>,
        custom_prompt: Option<&str>,
    ) -> Result<serde_json::Value, PluginError> {
        let base_url = self.get_base_url();
        let model = self.get_model();

        // For local llama-server instances, API key is optional.
        let api_key = match &self.api_key {
            Some(key) => key.clone(),
            None => {
                if base_url == OPENROUTER_JEV_BASE_URL {
                    return Err(PluginError::Execution {
                        name: self.name.clone(),
                        reason: "OPENROUTER_API_KEY not set".to_string(),
                    });
                }
                String::new()
            }
        };

        // Construct the request based on whether we're using OpenRouter or a local llama-server.
        let url = format!("{}/v1/chat/completions", base_url);

        // Build a system prompt that instructs bounded decision-making.
        let mut messages = vec![serde_json::json!({
            "role": "system",
            "content": "You are a decision-making assistant. Given the state and available options, choose the most appropriate response. Return only the option name exactly as shown, nothing else."
        })];

        // Use custom prompt if provided, otherwise build from state and questions.
        let user_content = match custom_prompt {
            Some(prompt) => prompt.to_string(),
            None => {
                let mut content = format!("State: {}\n", state);
                for q in &questions {
                    if let Some(name) = q.get("name").and_then(|v| v.as_str()) {
                        content.push_str(&format!("Question: {}\n", name));
                        if let Some(options) = q.get("options").and_then(|v| v.as_array()) {
                            for opt in options.iter() {
                                if let Some(opt_str) = opt.as_str() {
                                    content.push_str(&format!("  {}\n", opt_str));
                                }
                            }
                        }
                    }
                }
                content
            }
        };

        messages.push(serde_json::json!({
            "role": "user",
            "content": user_content
        }));

        // Use higher max_tokens for compression tasks (reasoning models need more space).
        let max_tokens = if state.get("text_to_compress").is_some() {
            200
        } else {
            50
        };

        let request = serde_json::json!({
            "model": model,
            "messages": messages,
            "temperature": 0.1,
            "max_tokens": max_tokens
        });

        let mut req = self
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .body(request.to_string());

        // Add authorization header if API key is available.
        if !api_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", api_key));
        }

        let response = req.send().await.map_err(|e| PluginError::Execution {
            name: self.name.clone(),
            reason: format!("HTTP request failed: {}", e),
        })?;

        let status = response.status();
        let body = response.text().await.map_err(|e| PluginError::Execution {
            name: self.name.clone(),
            reason: format!("Failed to read response: {}", e),
        })?;

        if !status.is_success() {
            return Err(PluginError::Execution {
                name: self.name.clone(),
                reason: format!("API error ({}): {}", status, body),
            });
        }

        // Parse the chat completion response.
        let parsed: serde_json::Value =
            serde_json::from_str(&body).map_err(PluginError::Serialization)?;

        // Debug: log raw response for troubleshooting.
        println!("DEBUG: Raw response from {}:", base_url);
        println!("DEBUG: {}", body);

        // Extract content from choices[0].message.content or reasoning_content.
        if let Some(choices) = parsed.get("choices").and_then(|c| c.as_array())
            && !choices.is_empty()
            && let Some(message) = choices[0].get("message")
        {
            // Try content first, fall back to reasoning_content for reasoning models.
            let content = message
                .get("content")
                .and_then(|v| v.as_str())
                .or_else(|| message.get("reasoning_content").and_then(|v| v.as_str()));

            if let Some(text) = content {
                // Return the content as a JSON object with the answer.
                return Ok(serde_json::json!({ "answer": text }));
            }
        }

        Err(PluginError::Execution {
            name: self.name.clone(),
            reason: "No response content in choices".to_string(),
        })
    }
}
