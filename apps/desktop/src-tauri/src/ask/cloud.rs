use super::{prompt, Error, Event, Passage};
use crate::memory::MemorySection;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use tauri::{ipc::Channel, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

// The native review lists every shared file range; the payload carries those lines.
const CLOUD_BYTES: usize = 24 * 1024;
const REVIEW_TEXT_CHARS: usize = 600;
pub(crate) const SERVICE: &str = "dev.turingcore.ide";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Provider {
    OpenRouter,
    Anthropic,
    OpenAi,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenRouter => "OpenRouter",
            Self::Anthropic => "Anthropic",
            Self::OpenAi => "OpenAI",
        }
    }

    pub fn endpoint(self) -> &'static str {
        match self {
            Self::OpenRouter => "https://openrouter.ai/api/v1/chat/completions",
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
            Self::OpenAi => "https://api.openai.com/v1/chat/completions",
        }
    }

    fn account(self) -> &'static str {
        match self {
            Self::OpenRouter => "ask-openrouter",
            Self::Anthropic => "ask-anthropic",
            Self::OpenAi => "ask-openai",
        }
    }
}

pub struct CloudModel {
    pub id: &'static str,
    pub provider: Provider,
    pub api_model: &'static str,
    pub label: &'static str,
}

impl CloudModel {
    fn openrouter(&self) -> bool {
        self.provider == Provider::OpenRouter
    }

    pub fn output_tokens(&self, requested: u32) -> u32 {
        if self.openrouter() {
            requested
        } else {
            requested.max(8192)
        }
    }

    pub fn agent_output_tokens(&self) -> u32 {
        if self.openrouter() {
            4096
        } else {
            32000
        }
    }

    pub fn effort(&self, agent: bool) -> Option<&'static str> {
        match (self.openrouter(), agent) {
            (true, _) => None,
            (false, true) => Some("high"),
            (false, false) => Some("medium"),
        }
    }

    pub fn notice(&self) -> &'static str {
        match (self.provider, self.api_model) {
            (Provider::OpenRouter, _) => "Providers that store or train on request data are excluded.",
            (Provider::Anthropic, "claude-fable-5-2") => "Anthropic receives this request under its API data policy. Anthropic retains requests to Claude Fable 5.2 for 30 days.",
            (Provider::Anthropic, _) => "Anthropic receives this request under its API data policy.",
            (Provider::OpenAi, _) => "OpenAI receives this request under its API data policy. Turing asks it not to store the response (store: false).",
        }
    }

    /// Who receives the request, as the consent text names it.
    pub(crate) fn recipient(&self) -> String {
        if self.openrouter() {
            format!("OpenRouter ({}) and its hosting provider", self.api_model)
        } else {
            format!("{} ({})", self.provider.name(), self.label)
        }
    }
}

pub static MODELS: [CloudModel; 4] = [
    CloudModel {
        id: "openrouter-qwen3-coder",
        provider: Provider::OpenRouter,
        api_model: "qwen/qwen3-coder",
        label: "Qwen3-Coder via OpenRouter",
    },
    CloudModel {
        id: "anthropic-claude-opus-5-5",
        provider: Provider::Anthropic,
        api_model: "claude-opus-5-5",
        label: "Claude Opus 5.5",
    },
    CloudModel {
        id: "anthropic-claude-fable-5-2",
        provider: Provider::Anthropic,
        api_model: "claude-fable-5-2",
        label: "Claude Fable 5.2",
    },
    CloudModel {
        id: "openai-gpt-6-3-astra",
        provider: Provider::OpenAi,
        api_model: "gpt-6.3-astra",
        label: "GPT-6.3 Astra",
    },
];

pub fn model(id: &str) -> Option<&'static CloudModel> {
    MODELS.iter().find(|m| m.id == id)
}

pub fn by_api_model(api: &str) -> Option<&'static CloudModel> {
    MODELS.iter().find(|m| m.api_model == api)
}

/// What Auto routes to when the local model is down.
pub(crate) fn auto() -> &'static CloudModel {
    &MODELS[0]
}

fn entry(provider: Provider) -> Result<keyring::Entry, Error> {
    keyring::Entry::new(SERVICE, provider.account()).map_err(|_| Error::CredentialStore)
}

#[cfg(test)]
thread_local! {
    /// Stands in for the keychain; set per test thread, never reachable from commands.
    pub(crate) static TEST_KEY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn key(provider: Provider) -> Result<String, Error> {
    #[cfg(test)]
    if let Some(key) = TEST_KEY.with(|k| k.borrow().clone()) {
        return Ok(key);
    }
    match entry(provider)?.get_password() {
        Ok(key) => Ok(key),
        Err(keyring::Error::NoEntry) => Err(Error::CloudKeyRequired),
        Err(_) => Err(Error::CredentialStore),
    }
}

fn authorization(provider: Provider) -> Result<HeaderValue, Error> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", key(provider)?))
        .map_err(|_| Error::InvalidCloudKey)?;
    value.set_sensitive(true);
    Ok(value)
}

/// A POST to the model's endpoint carrying only its own provider's key header.
pub(crate) fn request(
    client: &reqwest::Client,
    model: &CloudModel,
) -> Result<reqwest::RequestBuilder, Error> {
    Ok(client
        .post(model.provider.endpoint())
        .headers(headers(model.provider)?))
}

/// The content type and only `provider`'s own key headers; the one place key headers are built.
pub(crate) fn headers(provider: Provider) -> Result<HeaderMap, Error> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    match provider {
        Provider::OpenRouter | Provider::OpenAi => {
            headers.insert(AUTHORIZATION, authorization(provider)?);
        }
        Provider::Anthropic => {
            let mut key = HeaderValue::from_str(&key(Provider::Anthropic)?)
                .map_err(|_| Error::InvalidCloudKey)?;
            key.set_sensitive(true);
            headers.insert("x-api-key", key);
            headers.insert("anthropic-version", HeaderValue::from_static("2026-10-21"));
        }
    }
    Ok(headers)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum CredentialAction {
    Status,
    Save { key: String },
    Remove,
}

#[tauri::command]
pub async fn ask_cloud_credential(
    window: WebviewWindow,
    provider: Provider,
    action: CredentialAction,
) -> Result<bool, Error> {
    crate::windows::workbench(&window).map_err(|_| Error::WorkspaceDenied)?;
    tauri::async_runtime::spawn_blocking(move || {
        let entry = entry(provider)?;
        match action {
            CredentialAction::Status => match entry.get_password() {
                Ok(_) => Ok(true),
                Err(keyring::Error::NoEntry) => Ok(false),
                Err(_) => Err(Error::CredentialStore),
            },
            CredentialAction::Save { key } => {
                let key = key.trim();
                if key.is_empty()
                    || key.len() > 512
                    || !key.bytes().all(|byte| byte.is_ascii_graphic())
                {
                    return Err(Error::InvalidCloudKey);
                }
                entry
                    .set_password(key)
                    .map_err(|_| Error::CredentialStore)?;
                Ok(true)
            }
            CredentialAction::Remove => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(false),
                Err(_) => Err(Error::CredentialStore),
            },
        }
    })
    .await
    .map_err(|_| Error::CredentialStore)?
}

pub(super) fn prepare(
    question: &str,
    conventions: Option<&str>,
    passages: &mut Vec<Passage>,
    partial: &mut bool,
    selected: bool,
) -> Result<String, Error> {
    // Memory travels in its own message with its own 24 KiB cap, so it is not counted here.
    loop {
        let payload = prompt(question, conventions, passages, selected);
        if payload.len() <= CLOUD_BYTES {
            return Ok(payload);
        }
        // Trim retrieved passages only; the user's selection is never dropped.
        if passages.len() <= usize::from(selected) {
            return Err(Error::CloudQuestionTooLong);
        }
        passages.pop();
        *partial = true;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn approve(
    window: &WebviewWindow,
    events: &Channel<Event>,
    model: &CloudModel,
    payload: String,
    bytes: usize,
    review: String,
    passages: &[Passage],
    check: &impl Fn() -> Result<(), Error>,
) -> Result<String, Error> {
    events
        .send(approval_event(passages, bytes))
        .map_err(|_| Error::Cancelled)?;
    approve_review(
        window,
        format!("Send this Ask request to {}?", model.provider.name()),
        payload,
        review,
        check,
    )
    .await
}

/// The native per-request consent dialog; returns `payload` only if the developer agrees.
pub(crate) async fn approve_review(
    window: &WebviewWindow,
    title: String,
    payload: String,
    review: String,
    check: &impl Fn() -> Result<(), Error>,
) -> Result<String, Error> {
    let window = window.clone();
    approved_payload(payload, review, check, |preview| async move {
        tauri::async_runtime::spawn_blocking(move || {
            window
                .dialog()
                .message(preview)
                .title(&title)
                .parent(&window)
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Send once".into(),
                    "Cancel".into(),
                ))
                .blocking_show()
        })
        .await
        .map_err(|_| Error::InferenceFailed)
    })
    .await
}

/// A rough pre-send estimate (about four bytes per token); OpenRouter reports measured usage.
fn estimated_tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

fn approval_event(passages: &[Passage], bytes: usize) -> Event {
    Event::AwaitingCloudApproval {
        sources: passages
            .iter()
            .map(|passage| passage.source.clone())
            .collect(),
        estimated_input_tokens: estimated_tokens(bytes),
    }
}

pub(super) fn review(
    model: &CloudModel,
    question: &str,
    conventions: Option<&str>,
    memory: Option<&MemorySection>,
    passages: &[Passage],
    bytes: usize,
) -> String {
    let clip = |text: &str| {
        let mut clipped: String = text.chars().take(REVIEW_TEXT_CHARS).collect();
        if clipped.len() < text.len() {
            clipped.push('…');
        }
        dialog_text(&clipped)
    };
    let mut review = format!(
        "{} will receive the question, the full text of the workspace lines listed below, any saved conventions and any project memory. {} This approval applies to one request ({} KB, ≈{} input tokens (estimate)).\n\nQuestion: {}",
        model.recipient(),
        model.notice(),
        bytes.div_ceil(1024),
        estimated_tokens(bytes),
        clip(question)
    );
    if let Some(conventions) = conventions {
        review.push_str("\nConventions: ");
        review.push_str(&clip(conventions));
    }
    if let Some(memory) = memory {
        // Listed in full: the developer approves exactly the text that is sent.
        review.push_str(&format!(
            "\nProject memory (brief and {} lessons): {}",
            memory.lesson_ids.len(),
            dialog_text(&memory.text)
        ));
    }
    if passages.is_empty() {
        review.push_str("\n\nNo workspace lines are included.");
    } else {
        review.push_str("\n\nWorkspace lines:");
        for passage in passages {
            let source = &passage.source;
            review.push_str(&format!(
                "\n• {}:{}–{}",
                clip(&source.relative_path),
                source.start_line,
                source.end_line
            ));
        }
    }
    review
}

async fn approved_payload<F: std::future::Future<Output = Result<bool, Error>>>(
    payload: String,
    review: String,
    check: &impl Fn() -> Result<(), Error>,
    confirm: impl FnOnce(String) -> F,
) -> Result<String, Error> {
    check()?;
    if !confirm(review).await? {
        return Err(Error::CloudConsentDeclined);
    }
    check()?;
    Ok(payload)
}

pub(crate) fn dialog_text(payload: &str) -> String {
    let mut visible = String::with_capacity(payload.len());
    for ch in payload.chars() {
        // GTK's native message description is a printf format string.
        // Show bidi controls explicitly so they cannot reorder the preview.
        if matches!(ch, '%' | '<' | '>' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}')
        {
            visible.extend(ch.escape_unicode());
        } else {
            visible.push(ch);
        }
    }
    visible
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn table_ids_are_unique_and_lookup_refuses_unknown() {
        let mut ids: Vec<_> = MODELS.iter().map(|m| m.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), MODELS.len());
        let mut apis: Vec<_> = MODELS.iter().map(|m| m.api_model).collect();
        apis.sort_unstable();
        apis.dedup();
        assert_eq!(
            apis.len(),
            MODELS.len(),
            "by_api_model needs unique api_model"
        );
        assert_eq!(
            model("openai-gpt-6-3-astra").unwrap().api_model,
            "gpt-6.3-astra"
        );
        assert!(model("gpt-6.3-astra").is_none());
        assert!(model("").is_none());
    }

    #[test]
    fn each_provider_sends_only_its_own_key_header() {
        TEST_KEY.with(|k| *k.borrow_mut() = Some("test-key".into()));
        let client = reqwest::Client::new();
        for (id, host) in [
            ("openrouter-qwen3-coder", "openrouter.ai"),
            ("openai-gpt-6-3-astra", "api.openai.com"),
        ] {
            let built = request(&client, model(id).unwrap())
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(built.url().host_str(), Some(host));
            let auth = built.headers().get("authorization").unwrap();
            assert!(auth.is_sensitive());
            assert!(built.headers().get("x-api-key").is_none());
            assert_eq!(built.headers().get_all("content-type").iter().count(), 1);
        }
        TEST_KEY.with(|k| *k.borrow_mut() = None);
    }

    #[test]
    fn anthropic_sends_x_api_key_and_version_only() {
        TEST_KEY.with(|k| *k.borrow_mut() = Some("sk-ant-test".into()));
        let built = request(
            &reqwest::Client::new(),
            model("anthropic-claude-opus-5-5").unwrap(),
        )
        .unwrap()
        .build()
        .unwrap();
        TEST_KEY.with(|k| *k.borrow_mut() = None);
        assert_eq!(built.url().host_str(), Some("api.anthropic.com"));
        let key = built.headers().get("x-api-key").unwrap();
        assert_eq!(key, "sk-ant-test");
        assert!(key.is_sensitive());
        assert_eq!(
            built.headers().get("anthropic-version").unwrap(),
            "2026-10-21"
        );
        assert!(built.headers().get("authorization").is_none());
        assert_eq!(built.headers().get_all("content-type").iter().count(), 1);
    }

    #[test]
    fn fable_consent_states_thirty_day_retention() {
        let retention = "Anthropic retains requests to Claude Fable 5.2 for 30 days.";
        assert!(model("anthropic-claude-fable-5-2")
            .unwrap()
            .notice()
            .contains(retention));
        assert!(!model("anthropic-claude-opus-5-5")
            .unwrap()
            .notice()
            .contains(retention));
        for id in ["anthropic-claude-opus-5-5", "anthropic-claude-fable-5-2"] {
            let m = model(id).unwrap();
            let text = review(m, "Why?", None, None, &[], 10);
            assert!(text.contains(&format!("Anthropic ({})", m.label)));
            assert!(text.contains(m.notice()));
        }
    }

    #[test]
    fn consent_names_provider_model_and_notice() {
        let openai = model("openai-gpt-6-3-astra").unwrap();
        let text = review(openai, "Why?", None, None, &[], 10);
        assert!(text.contains("OpenAI (GPT-6.3 Astra)"));
        assert!(text.contains(openai.notice()));
        assert!(!text.contains("hosting provider"));
        assert_eq!(
            review(auto(), "Why?", None, None, &[], 10),
            "OpenRouter (qwen/qwen3-coder) and its hosting provider will receive the question, the full text of the workspace lines listed below, any saved conventions and any project memory. Providers that store or train on request data are excluded. This approval applies to one request (1 KB, ≈3 input tokens (estimate)).\n\nQuestion: Why?\n\nNo workspace lines are included."
        );
    }

    #[test]
    fn renders_dialog_metacharacters_and_bidi_controls_as_literal_escapes() {
        assert_eq!(
            dialog_text("first 50% <tag> \u{202e}"),
            r"first 50\u{25} \u{3c}tag\u{3e} \u{202e}"
        );
    }

    #[test]
    fn includes_saved_conventions_inside_the_reviewed_cloud_payload() {
        let payload = prepare(
            "How?",
            Some("Use snake_case."),
            &mut Vec::new(),
            &mut false,
            false,
        )
        .unwrap();
        assert!(payload.contains("User-approved project conventions: \"Use snake_case.\""));
    }

    fn passage(path: &str, text: String) -> Passage {
        Passage {
            source: crate::ask::Source {
                relative_path: path.into(),
                version: "v1".into(),
                start_line: 1,
                end_line: 12,
            },
            text,
            score: 1,
        }
    }

    #[test]
    fn trims_cloud_payload_and_lists_every_shared_range_in_the_review() {
        let mut passages: Vec<_> = (0..8)
            .map(|index| passage(&format!("src/{index}%.rs"), "x".repeat(6 * 1024)))
            .collect();
        let mut partial = false;
        let payload = prepare("Where?", None, &mut passages, &mut partial, false).unwrap();
        assert!(payload.len() <= CLOUD_BYTES);
        assert!(partial);
        assert_eq!(passages.len(), 3);
        let review = review(
            auto(),
            "50% <done>",
            Some("Tabs"),
            None,
            &passages,
            payload.len(),
        );
        assert!(review.contains("Question: 50\\u{25} \\u{3c}done\\u{3e}"));
        assert!(review.contains("Conventions: Tabs"));
        assert!(review.contains("Providers that store or train on request data are excluded."));
        for index in 0..3 {
            assert!(review.contains(&format!("• src/{index}{}.rs:1–12", r"\u{25}")));
        }
        assert!(!review.contains("src/3"));
        assert!(review.contains(&format!(
            "({} KB, ≈{} input tokens (estimate))",
            payload.len().div_ceil(1024),
            payload.len().div_ceil(4)
        )));
        let event = serde_json::to_value(approval_event(&passages, payload.len())).unwrap();
        assert_eq!(event["kind"], "awaitingCloudApproval");
        assert_eq!(event["estimatedInputTokens"], payload.len().div_ceil(4));
        assert_eq!(event["sources"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn keeps_the_selection_first_while_trimming_and_fails_when_it_alone_is_too_long() {
        let mut passages: Vec<_> = (0..8)
            .map(|index| passage(&format!("src/{index}.rs"), "x".repeat(6 * 1024)))
            .collect();
        let selection = passage("src/chosen.rs", "y".repeat(16 * 1024));
        assert!(crate::ask::with_selection(&mut passages, Some(selection)));
        let mut partial = false;
        let payload = prepare("Why?", None, &mut passages, &mut partial, true).unwrap();
        assert!(payload.len() <= CLOUD_BYTES);
        assert!(partial);
        assert_eq!(passages[0].source.relative_path, "src/chosen.rs");
        assert!(payload.contains(r#"{"endLine":12,"file":"src/chosen.rs","id":1"#));
        assert!(review(auto(), "Why?", None, None, &passages, payload.len())
            .contains("• src/chosen.rs:1–12"));

        // JSON escaping doubles quotes, so this 16 KiB selection cannot fit by itself.
        let mut passages = vec![passage("src/chosen.rs", "\"".repeat(16 * 1024))];
        assert_eq!(
            prepare("Why?", None, &mut passages, &mut false, true),
            Err(Error::CloudQuestionTooLong)
        );
        assert_eq!(passages.len(), 1);
    }

    #[test]
    fn the_cloud_review_lists_project_memory() {
        let section = MemorySection {
            binding: None,
            text: "Project memory approved.\n\n- Use 50% <tabs>.".into(),
            brief_version: 2,
            lesson_ids: vec![uuid::Uuid::nil()],
        };
        let review = review(auto(), "Why?", None, Some(&section), &[], 10);
        assert!(review.contains("Project memory (brief and 1 lessons): Project memory approved."));
        assert!(review.contains(r"Use 50\u{25} \u{3c}tabs\u{3e}."));
        assert!(!super::review(auto(), "Why?", None, None, &[], 1).contains("Project memory"));
    }

    #[test]
    fn memory_does_not_change_the_cloud_budget() {
        // A selection just under the v0.4 cap still fits however escape-heavy the memory is.
        let mut passages = vec![passage("src/chosen.rs", "y".repeat(16 * 1024))];
        let baseline = prepare("Why?", None, &mut passages, &mut false, true).unwrap();
        assert!(baseline.len() <= CLOUD_BYTES && baseline.len() > CLOUD_BYTES - 8 * 1024);
        let memory = "\"\n".repeat(12 * 1024);
        assert_eq!(
            crate::ask::request_messages(Some(&memory), &baseline)
                .iter()
                .map(|m| m["role"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["system", "system", "user"]
        );
        assert_eq!(passages.len(), 1);
    }

    #[test]
    fn approval_binds_the_payload_and_rechecks_workspace_access() {
        tauri::async_runtime::block_on(async {
            let payload = String::from("Question and workspace excerpt");
            assert_eq!(
                approved_payload(payload.clone(), "Review".into(), &|| Ok(()), |_| async {
                    Ok(false)
                })
                .await,
                Err(Error::CloudConsentDeclined)
            );
            assert_eq!(
                approved_payload(
                    payload.clone(),
                    "Review".into(),
                    &|| Ok(()),
                    |preview| async move {
                        assert_eq!(preview, "Review");
                        Ok(true)
                    }
                )
                .await,
                Ok(payload.clone())
            );
            let revoked = Cell::new(false);
            let check = || {
                if revoked.get() {
                    Err(Error::WorkspaceDenied)
                } else {
                    Ok(())
                }
            };
            assert_eq!(
                approved_payload(payload, "Review".into(), &check, |_| async {
                    revoked.set(true);
                    Ok(true)
                })
                .await,
                Err(Error::WorkspaceDenied)
            );
        });
    }
}
