use std::env;
use std::fmt;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use xgen_adapter_filesystem::{
    APPLY_PATCH_CAPABILITY_ID, APPLY_PATCH_CONTRACT_VERSION, FILESYSTEM_READ_SCOPE,
    FILESYSTEM_WRITE_SCOPE, LIST_DIRECTORY_CAPABILITY_ID, LIST_DIRECTORY_CONTRACT_VERSION,
    MAX_APPLY_PATCH_BYTES, MAX_APPLY_PATCH_EDITS, MAX_DIRECTORY_SCAN_ENTRIES,
    MAX_LIST_DIRECTORY_ENTRIES, MAX_QUERY_OUTPUT_CANONICAL_BYTES,
    MAX_READ_TEXT_LINES_CONTENT_BYTES, MAX_READ_TEXT_LINES_COUNT, MAX_READ_TEXT_LINES_FILE_BYTES,
    MAX_SEARCH_FILE_BYTES, MAX_SEARCH_MATCHES, MAX_SEARCH_PREVIEW_BYTES, MAX_SEARCH_QUERY_BYTES,
    MAX_SEARCH_QUERY_UNICODE_SCALARS, MAX_SEARCH_TOTAL_BYTES, MAX_SEARCH_VISITED_ENTRIES,
    MAX_WRITE_ATOMIC_BYTES, READ_TEXT_CAPABILITY_ID, READ_TEXT_CONTRACT_VERSION,
    READ_TEXT_LINES_CAPABILITY_ID, READ_TEXT_LINES_CONTRACT_VERSION, ReadTextLimits,
    SEARCH_TEXT_CAPABILITY_ID, SEARCH_TEXT_CONTRACT_VERSION, STAT_CAPABILITY_ID,
    STAT_CONTRACT_VERSION, WRITE_ATOMIC_CAPABILITY_ID, WRITE_ATOMIC_CONTRACT_VERSION, WorkspaceId,
    WorkspaceResourceResolver, WorkspaceRoot,
};
use xgen_adapter_process::{
    MAX_CAPTURE_BYTES, MAX_PROCESS_TIMEOUT_MS, MIN_CAPTURE_BYTES, PROCESS_EXECUTE_CAPABILITY_ID,
    PROCESS_EXECUTE_CONTRACT_VERSION, PROCESS_EXECUTE_SCOPE, ProcessResourceResolver,
    TERMINAL_SCOPE, TERMINAL_VERSION, TerminalOperation, WEB_SEARCH_CAPABILITY_ID,
    WEB_SEARCH_CONTRACT_VERSION, WEB_SEARCH_SCOPE, resolve_terminal_session,
    resolve_web_search_query, terminal_supported,
};
use xgen_domain::{
    Architecture, CapabilityDefinitionBody, CapabilityInstanceBody, CapabilityRef, DataBoundary,
    EffectClass, GrantLifetime, OperatingSystem, Platform, PolicySource, PolicySourceKind,
    ProtocolDocument, TrustLevel,
};
use xgen_local_store::{ExpectedHead, RunStore, SqliteRunStore};
use xgen_policy::{
    PolicyAllowance, PolicyContribution, PolicyInputs, ResolvedPermissionRequest,
    ResourceResolutionFailure, ResourceResolver,
};
use xgen_provider_openai::{
    BearerCredential, EvaluationProposalStepLimit, OpenAiCompatibilityCheckFailure,
    OpenAiCompatibilityChecker, OpenAiJsonTask, OpenAiModelCheckFailure, OpenAiModelChecker,
    OpenAiPlanner, OpenAiPlannerConfig, OpenAiPlannerConfigError, ProviderRejection,
};
use xgen_runtime::{
    AgentLoop, AgentLoopQuiescence, AgentLoopTick, CapabilityRegistry, DirectExecutor,
    EffectAdapterRegistry, EffectVerifierRegistry, EventFactory, EventFactoryError, EventMetadata,
    LocalRunLease, MaterialProviderRegistry, PlanMaterializationRequest, PlanMaterializer,
    PlanMaterializerFailure, PlanProposal, PlannerCallRequest, PlannerPort, PlannerPortFailure,
    PlanningConstraint, ProposalRejection, RequiredRouteFeatures, RouteRequest,
};
use xgen_workgraph::{
    CompletionOutputRecord, ModelCallRejectionReason, ModelCallStatus, ModelCallUnknownReason,
    PlannedExecutionProfile, ReconstructableMaterialReference, RunEvent, RunEventBody, RunState,
    StepStatus, derive_frontier,
};

use crate::allow_file::{ALLOW_FILE_PROVIDER_ID, AllowFileCatalog};
use crate::allow_path::WorkspaceReadAuthorization;
use crate::allow_process::{
    PROCESS_EXECUTABLE_CATALOG_PROFILE, ProcessExecutionAuthorization, ProcessTooling,
    SAFE_PROCESS_ENVIRONMENT_PROFILE,
};
use crate::driver::{
    ApprovalDecision, ApprovalPort, ApprovalPortFailure, DriverOutcome, DriverProgress,
    DriverProgressControl, FollowUpInbox, PlannedRouteFailure, PlannedRoutePort, RunDriver,
};
use crate::graph_discovery::{self, DiscoveryCatalog};
use crate::manifest::{ManifestBudget, RunManifest};
use crate::material_catalog::DiscoveryMaterial;
use crate::material_catalog::{
    MAX_RECIPE_BYTES, PROCESS_MATERIAL_PROVIDER_ID, PROCESS_RECIPE_DOMAIN,
    PROCESS_RECIPE_FORMAT_VERSION, ProcessMaterialProvider, ProcessMaterializer,
    RunMaterialCatalog, TERMINAL_RECIPE_DOMAIN, TERMINAL_RECIPE_FORMAT_VERSION,
    WEB_SEARCH_RECIPE_DOMAIN, WEB_SEARCH_RECIPE_FORMAT_VERSION,
    WORKSPACE_READ_MATERIAL_CATALOG_SCHEMA_VERSION, WORKSPACE_READ_MATERIAL_PROVIDER_ID,
    WORKSPACE_READ_RECIPE_DOMAIN, WORKSPACE_READ_RECIPE_FORMAT_VERSION,
    WorkspaceReadMaterialProvider, WorkspaceReadMaterializer,
};
use crate::model_profile::{InferenceLimits, RequestOptions};
use crate::run_layout::{RunLayout, discover_state_root, generate_run_id};

const WORKSPACE_ID: &str = "primary";
const WORKSPACE_IDENTITY_PROFILE: &str = "xgeny.fs.workspace-root-identity.v1";
const DEFAULT_PLANNER_ID: &str = "xgeny.cli.openai";
/// Maximum UTF-8 goal size for headless runs. Independent of the planner's
/// bounded context, model-call budget, and capability permissions.
#[cfg(not(windows))]
pub const MAX_GOAL_BYTES: usize = 64 * 1024;
/// Windows command lines have a lower OS bound; retain the legacy allowance.
#[cfg(windows)]
pub const MAX_GOAL_BYTES: usize = 16 * 1024;
/// Upper bound for one foreground invocation's tick budget.
pub const MAX_TICKS: u32 = 1_024;
const MODEL_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const LOCAL_EXECUTION_PROFILE_DOMAIN: &str = "xgeny.cli.local-execution-profile/v1";
const WORKSPACE_DISCOVERY_PROFILE_DOMAIN: &str =
    "xgeny.cli.workspace-filesystem-execution-profile/v3";
const ROUTE_PROFILE: &str = "xgeny.cli.exact-read-only-route/v1";
const MATERIALIZER_PROFILE: &str = "xgeny.cli.allow-file-materializer/v1";
const APPROVAL_PROFILE: &str = "xgeny.cli.exact-catalog-read-approval/v1";
const HOST_POLICY_PROFILE: &str = "xgeny.cli.host-exact-catalog-read/v1";
const WORKSPACE_HOST_POLICY_PROFILE: &str = "xgeny.cli.host-workspace-descendant-fs/v3";
const USER_READ_POLICY_PROFILE: &str = "xgeny.cli.explicit-allow-read-flag/v1";
const USER_WRITE_POLICY_PROFILE: &str = "xgeny.cli.explicit-allow-write-flag/v1";
const WORKSPACE_ROUTE_PROFILE: &str = "xgeny.cli.workspace-filesystem-route/v3";
const WORKSPACE_MATERIALIZER_PROFILE: &str = "xgeny.cli.durable-workspace-fs-materializer/v3";
const WORKSPACE_APPROVAL_PROFILE: &str = "xgeny.cli.workspace-fs-approval/v3";
const WORKSPACE_PLANNING_CONSTRAINT_PROFILE: &str = "xgeny.cli.workspace-fs-scope-constraint/v3";
const PROCESS_EXECUTION_PROFILE_DOMAIN: &str = "xgeny.cli.process-execution-profile/v1";
const PROCESS_ROUTE_PROFILE: &str = "xgeny.cli.process-route/v1";
const PROCESS_MATERIALIZER_PROFILE: &str = "xgeny.cli.durable-process-materializer/v1";
const PROCESS_APPROVAL_PROFILE: &str = "xgeny.cli.process-approval/v1";
const PROCESS_HOST_POLICY_PROFILE: &str = "xgeny.cli.host-process-catalog/v1";
const USER_EXECUTE_POLICY_PROFILE: &str = "xgeny.cli.explicit-allow-execute-flag/v1";
const PROCESS_PLANNING_CONSTRAINT_PROFILE: &str = "xgeny.cli.process-catalog-constraint/v1";
const TERMINAL_HOST_POLICY_PROFILE: &str = "xgen.cli.host-owned-terminal/v1";
const WEB_SEARCH_HOST_POLICY_PROFILE: &str = "xgen.cli.host-catalogued-web-search/v1";

/// One new local Run invocation. Remote model transfer and local reads are separate decisions.
#[allow(clippy::struct_excessive_bools)] // Four independent process-local consent gates.
pub struct LocalRunRequest {
    pub goal: String,
    pub workspace: PathBuf,
    pub base_url: String,
    pub planner_id: String,
    pub model: String,
    pub tokenizer: String,
    pub credential: Option<BearerCredential>,
    pub inference_limits: InferenceLimits,
    pub request_options: RequestOptions,
    pub allow_files: Vec<String>,
    pub allow_dirs: Vec<String>,
    pub allow_executables: Vec<String>,
    pub allow_remote_model_egress: bool,
    pub allow_read: bool,
    /// Per-invocation HTTP authentication environment references; values stay host-only.
    pub bearer_env_for: std::collections::BTreeMap<String, String>,
    pub allow_write: bool,
    pub allow_execute: bool,
    pub max_ticks: u32,
    /// Host-selected agent loop budget for workspace discovery; `None` keeps the built-in one.
    pub max_model_turns: Option<u32>,
    /// Optional local JSON object schema; enables receipt-execution-report/v1 final output.
    pub final_response_schema: Option<serde_json::Value>,
    /// Optional exact process checks required before completion. Requires a response schema.
    pub completion_checks: Option<Vec<xgen_provider_openai::CompletionCheck>>,
    /// Admit `response_candidate` for a goal that plans no steps.
    ///
    /// Off, a goal needing only an answer closes as
    /// `proposal_rejected.completion_without_receipt_completed_plan`: the model
    /// has nothing to show a receipt for, and `completion_candidate` requires
    /// one. The REPL has always turned this on; `run` could not, so the same
    /// question answered interactively failed as a single invocation.
    pub conversation_responses: bool,
    /// Optional capability IDs; empty retains the full catalog. Saved for resume.
    pub capabilities: Vec<String>,
    /// Instructions typed while the Run executes (interactive sessions only, ADR-0092).
    pub follow_ups: Option<FollowUpInbox>,
}

impl LocalRunRequest {
    #[must_use]
    pub fn with_defaults(
        goal: String,
        workspace: PathBuf,
        base_url: String,
        model: String,
        tokenizer: String,
        allow_files: Vec<String>,
    ) -> Self {
        Self {
            goal,
            workspace,
            base_url,
            planner_id: DEFAULT_PLANNER_ID.to_owned(),
            model,
            tokenizer,
            credential: None,
            inference_limits: InferenceLimits::default(),
            request_options: RequestOptions::default(),
            allow_files,
            allow_dirs: Vec::new(),
            allow_executables: Vec::new(),
            allow_remote_model_egress: false,
            allow_read: false,
            bearer_env_for: std::collections::BTreeMap::new(),
            allow_write: false,
            allow_execute: false,
            max_ticks: 32,
            max_model_turns: None,
            final_response_schema: None,
            completion_checks: None,
            conversation_responses: false,
            capabilities: Vec::new(),
            follow_ups: None,
        }
    }
}

/// One continuation invocation. Completed Runs intentionally need no provider or workspace fields.
#[allow(clippy::struct_excessive_bools)] // Four independent process-local consent gates.
pub struct LocalResumeRequest {
    pub run_id: String,
    pub workspace: Option<PathBuf>,
    pub base_url: Option<String>,
    pub credential: Option<BearerCredential>,
    pub inference_limits: InferenceLimits,
    pub request_options: RequestOptions,
    pub allow_files: Vec<String>,
    pub allow_dirs: Vec<String>,
    pub allow_executables: Vec<String>,
    pub allow_remote_model_egress: bool,
    pub allow_read: bool,
    /// Per-invocation HTTP authentication environment references; values stay host-only.
    pub bearer_env_for: std::collections::BTreeMap<String, String>,
    pub allow_write: bool,
    pub allow_execute: bool,
    pub max_ticks: u32,
    /// Instructions typed while the Run executes (interactive sessions only, ADR-0092).
    pub follow_ups: Option<FollowUpInbox>,
}

/// Deferred provider settings resolved only when an incomplete Run needs model access.
/// The resumed request digest must match the immutable manifest before any inference.
pub struct ResolvedModelEndpoint {
    pub base_url: String,
    pub credential: Option<BearerCredential>,
    pub inference_limits: InferenceLimits,
    pub request_options: RequestOptions,
}

/// Process executable/environment snapshot reused by one interactive host session.
///
/// Construction hashes the selected executable targets and binds them to the physical workspace.
/// Cloning the value is cheap. The process adapter still revalidates the selected executable
/// immediately before every launch, so reuse does not turn the snapshot into a path trust bypass.
#[derive(Clone)]
pub struct LocalProcessSession {
    workspace_identity: String,
    tooling: Option<ProcessTooling>,
}

impl fmt::Debug for LocalProcessSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalProcessSession")
            .field("workspace_identity", &"<redacted>")
            .field("process_catalog", &self.tooling.is_some())
            .finish()
    }
}

/// Build a reusable, workspace-bound process snapshot for an interactive host.
///
/// # Errors
///
/// Returns a fixed configuration failure when the workspace or executable catalog is invalid.
pub fn prepare_local_process_session<I, S>(
    workspace_path: &Path,
    executable_specifications: I,
) -> Result<LocalProcessSession, PublicRunError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let workspace_id = WorkspaceId::new(WORKSPACE_ID).map_err(|_| PublicRunError::Internal)?;
    let workspace = WorkspaceRoot::open_ambient(workspace_path, workspace_id)
        .map_err(|_| PublicRunError::Configuration)?;
    let workspace_identity = workspace
        .physical_identity()
        .map_err(|_| PublicRunError::Configuration)?
        .as_str()
        .to_owned();
    let tooling = ProcessTooling::build(workspace_path, WORKSPACE_ID, executable_specifications)
        .map_err(|_| PublicRunError::Configuration)?;
    Ok(LocalProcessSession {
        workspace_identity,
        tooling,
    })
}

/// One explicit, non-durable model-catalog connectivity check.
pub struct ModelCheckRequest {
    pub base_url: String,
    pub model: String,
    pub tokenizer: String,
    pub credential: Option<BearerCredential>,
    pub inference_limits: InferenceLimits,
    pub request_options: RequestOptions,
}

/// Stable, redacted failure classes returned by `xgen model check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelCheckError {
    Configuration,
    InvalidBaseUrl,
    InvalidBasePath,
    InvalidModel,
    InvalidTokenizer,
    InvalidCredential,
    InsecureCredentialTransport,
    InsecureEndpointTransport,
    AuthenticationRejected,
    RateLimited,
    OutputTruncated,
    /// The inference probe answered, but not with a production-shaped document: the provider
    /// accepted the strict schema without enforcing it, or answered outside the envelope.
    IncompatibleResponse,
    Timeout,
    RequestRejected,
    Unavailable,
    InvalidResponse,
    ModelNotAdvertised,
}

impl ModelCheckError {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Configuration => "configuration_invalid",
            Self::InvalidBaseUrl => "base_url_invalid",
            Self::InvalidBasePath => "base_url_must_name_the_api_root",
            Self::InvalidModel => "model_invalid",
            Self::InvalidTokenizer => "tokenizer_invalid",
            Self::InvalidCredential => "api_key_invalid",
            Self::InsecureCredentialTransport => "api_key_requires_https",
            Self::InsecureEndpointTransport => "plaintext_endpoint_must_be_loopback",
            Self::AuthenticationRejected => "authentication_rejected",
            Self::RateLimited => "rate_limited",
            Self::OutputTruncated => "provider_output_truncated",
            Self::IncompatibleResponse => "chat_completions_incompatible",
            Self::Timeout => "timeout",
            Self::RequestRejected => "request_rejected",
            Self::Unavailable => "provider_unavailable",
            Self::InvalidResponse => "invalid_model_catalog",
            Self::ModelNotAdvertised => "model_not_advertised",
        }
    }

    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Configuration
            | Self::InvalidBaseUrl
            | Self::InvalidBasePath
            | Self::InvalidModel
            | Self::InvalidTokenizer
            | Self::InvalidCredential
            | Self::InsecureCredentialTransport
            | Self::InsecureEndpointTransport => 64,
            Self::InvalidResponse
            | Self::ModelNotAdvertised
            | Self::OutputTruncated
            | Self::IncompatibleResponse => 65,
            Self::AuthenticationRejected => 77,
            Self::RateLimited | Self::Timeout | Self::RequestRejected | Self::Unavailable => 69,
        }
    }
}

/// Stable, path-free result returned to the binary presentation layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalCommandResult {
    Responded {
        run_id: String,
        summary: String,
    },
    Completed {
        run_id: String,
        summary: String,
    },
    Paused {
        run_id: Option<String>,
        reason: PauseReason,
    },
    Rejected {
        run_id: String,
        reason: RejectionReason,
        /// The provider's own explanation when it refused the model call with a 4xx. Display
        /// only: it is not journaled, so a later inspection of the Run cannot show it.
        provider: Option<ProviderRejection>,
    },
    RecoveryRequired {
        run_id: String,
        reason: RecoveryReason,
    },
}

/// Check catalog access and exact model advertisement without Run state.
///
/// This sends exactly one `GET /v1/models`. It does not send a prompt or inference request and
/// never opens a workspace or local Run store. Any authentication enforced only by the inference
/// endpoint remains unverified until the first `run`.
///
/// # Errors
///
/// Returns only stable, redacted configuration, transport, status, and response classes.
pub fn check_openai_model(request: ModelCheckRequest) -> Result<(), ModelCheckError> {
    if crate::agy::is_agy(&request.base_url) {
        let model = request.model.clone();
        return if list_openai_models(request)?.contains(&model) {
            Ok(())
        } else {
            Err(ModelCheckError::ModelNotAdvertised)
        };
    }

    let ModelCheckRequest {
        base_url,
        model,
        tokenizer,
        credential,
        inference_limits: _,
        request_options: _,
    } = request;
    let config = OpenAiPlannerConfig::new(&base_url, DEFAULT_PLANNER_ID, &model, &tokenizer)
        .and_then(|config| config.with_timeout(MODEL_CHECK_TIMEOUT))
        .map_err(map_model_check_config)?;
    let mut checker =
        OpenAiModelChecker::new(config, credential).map_err(map_model_check_config)?;
    clear_model_check_rejection();
    checker.check().map_err(|error| {
        remember_model_check_rejection(checker.take_provider_rejection());
        map_model_check_failure(error)
    })
}

/// Return the bounded deterministic model catalog without creating Run state.
///
/// # Errors
///
/// Returns only stable, redacted configuration, transport, status, and response classes.
pub fn list_openai_models(request: ModelCheckRequest) -> Result<Vec<String>, ModelCheckError> {
    if crate::agy::is_agy(&request.base_url) {
        if request.credential.is_some() {
            return Err(ModelCheckError::InvalidCredential);
        }
        let spec = crate::agy::Spec::parse(&request.base_url)
            .map_err(|()| ModelCheckError::Configuration)?;
        return crate::agy::Transport::new(
            spec,
            &request.model,
            request.inference_limits.timeout(),
        )
        .map_err(|()| ModelCheckError::Configuration)?
        .models();
    }

    let ModelCheckRequest {
        base_url,
        model,
        tokenizer,
        credential,
        inference_limits: _,
        request_options: _,
    } = request;
    let config = OpenAiPlannerConfig::new(&base_url, DEFAULT_PLANNER_ID, &model, &tokenizer)
        .and_then(|config| config.with_timeout(MODEL_CHECK_TIMEOUT))
        .map_err(map_model_check_config)?;
    let mut checker =
        OpenAiModelChecker::new(config, credential).map_err(map_model_check_config)?;
    clear_model_check_rejection();
    checker.models().map_err(|error| {
        remember_model_check_rejection(checker.take_provider_rejection());
        map_model_check_failure(error)
    })
}

/// Send one explicit, host-validated Chat Completions compatibility probe without Run state.
///
/// # Errors
///
/// Returns only stable redacted failure classes and never exposes provider response bodies.
pub fn check_openai_compatibility(request: ModelCheckRequest) -> Result<(), ModelCheckError> {
    if crate::agy::is_agy(&request.base_url) {
        if request.credential.is_some() {
            return Err(ModelCheckError::InvalidCredential);
        }
        let config = planner_config(
            &request.base_url,
            DEFAULT_PLANNER_ID,
            &request.model,
            &request.tokenizer,
            request.inference_limits,
            request.request_options,
            false,
        )
        .map_err(|_| ModelCheckError::Configuration)?;
        let spec = crate::agy::Spec::parse(&request.base_url)
            .map_err(|()| ModelCheckError::Configuration)?;
        let mut transport =
            crate::agy::Transport::new(spec, &request.model, request.inference_limits.timeout())
                .map_err(|()| ModelCheckError::Configuration)?;
        return OpenAiCompatibilityChecker::with_external_transport(config, move |body, limit| {
            transport.send(body, limit)
        })
        .check()
        .map_err(map_compatibility_check_failure);
    }

    let ModelCheckRequest {
        base_url,
        model,
        tokenizer,
        credential,
        inference_limits,
        request_options,
    } = request;
    let config = compatibility_probe_config(
        &base_url,
        &model,
        &tokenizer,
        inference_limits,
        request_options,
    )?;
    let mut checker =
        OpenAiCompatibilityChecker::new(config, credential).map_err(map_model_check_config)?;
    clear_model_check_rejection();
    checker.check().map_err(|error| {
        let rejection = checker.take_provider_rejection();
        // The probe's failure class cannot tell a refused key from a refused request.
        let error = if rejection
            .as_ref()
            .is_some_and(ProviderRejection::is_authentication)
        {
            ModelCheckError::AuthenticationRejected
        } else {
            map_compatibility_check_failure(error)
        };
        remember_model_check_rejection(rejection);
        error
    })
}

/// The provider's explanation of the last failed model check in this process, for display.
///
/// Model checks return a stable `Copy` class; the bounded text travels beside it instead of
/// widening every caller's error type. A command runs one check sequence at a time.
static MODEL_CHECK_REJECTION: Mutex<Option<ProviderRejection>> = Mutex::new(None);

fn clear_model_check_rejection() {
    remember_model_check_rejection(None);
}

fn remember_model_check_rejection(rejection: Option<ProviderRejection>) {
    if let Ok(mut slot) = MODEL_CHECK_REJECTION.lock() {
        *slot = rejection;
    }
}

/// Take what the provider said when the last model check failed with a 4xx, if anything.
#[must_use]
pub fn take_model_check_rejection() -> Option<ProviderRejection> {
    MODEL_CHECK_REJECTION
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

/// Build a host JSON task client for the selected model profile, outside any Run.
///
/// It uses the compatibility probe's request semantics (output budget, timeout, response format,
/// thinking and parameter style). An agy profile uses its pinned CLI with a JSON-task closing.
///
/// # Errors
///
/// Returns stable redacted configuration classes.
pub fn json_task(request: ModelCheckRequest) -> Result<OpenAiJsonTask, ModelCheckError> {
    if crate::agy::is_agy(&request.base_url) {
        if request.credential.is_some() {
            return Err(ModelCheckError::InvalidCredential);
        }
        let config = planner_config(
            &request.base_url,
            DEFAULT_PLANNER_ID,
            &request.model,
            &request.tokenizer,
            request.inference_limits,
            request.request_options,
            false,
        )
        .map_err(|_| ModelCheckError::Configuration)?;
        let spec = crate::agy::Spec::parse(&request.base_url)
            .map_err(|()| ModelCheckError::Configuration)?;
        let mut transport =
            crate::agy::Transport::new(spec, &request.model, request.inference_limits.timeout())
                .map_err(|()| ModelCheckError::Configuration)?
                .for_json_task();
        return Ok(OpenAiJsonTask::with_external_transport(
            config,
            move |body, limit| transport.send(body, limit),
        ));
    }
    let ModelCheckRequest {
        base_url,
        model,
        tokenizer,
        credential,
        inference_limits,
        request_options,
    } = request;
    let config = compatibility_probe_config(
        &base_url,
        &model,
        &tokenizer,
        inference_limits,
        request_options,
    )?;
    OpenAiJsonTask::new(config, credential).map_err(map_model_check_config)
}

/// Build the compatibility probe with the exact non-secret request semantics of the production
/// planner: the same output token budget and the same inference wall-clock budget.
///
/// The catalog checks keep the shorter `MODEL_CHECK_TIMEOUT` because a `GET /v1/models` performs
/// no inference. A real strict-JSON inference on a local model scales with model size and cold
/// load, so a catalog-sized timeout produces spurious `timeout` failures during onboarding.
fn compatibility_probe_config(
    base_url: &str,
    model: &str,
    tokenizer: &str,
    limits: InferenceLimits,
    options: RequestOptions,
) -> Result<OpenAiPlannerConfig, ModelCheckError> {
    OpenAiPlannerConfig::new(base_url, DEFAULT_PLANNER_ID, model, tokenizer)
        .and_then(|config| config.with_max_output_tokens(limits.max_output_tokens()))
        .and_then(|config| config.with_timeout(limits.timeout()))
        .and_then(|config| config.with_response_format(options.response_format))
        .and_then(|config| config.with_thinking(options.thinking))
        .and_then(|config| config.with_parameter_style(options.parameter_style))
        .and_then(artifact_schema_from_environment)
        .map_err(map_model_check_config)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    RemoteModelEgressConsentRequired,
    ReadApprovalRequired,
    WriteApprovalRequired,
    ExecuteApprovalRequired,
    UserCancelled,
    TickBudgetExhausted,
    /// The agent loop stopped making progress; the payload says why.
    Quiescent(AgentLoopQuiescence),
}

impl PauseReason {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::RemoteModelEgressConsentRequired => "remote_model_egress_consent_required",
            Self::ReadApprovalRequired => "read_approval_required",
            Self::WriteApprovalRequired => "write_approval_required",
            Self::ExecuteApprovalRequired => "execute_approval_required",
            Self::UserCancelled => "user_cancelled",
            Self::TickBudgetExhausted => "tick_budget_exhausted",
            Self::Quiescent(_) => "quiescent",
        }
    }

    /// Stable code for why a quiescent Run stopped; `None` for every other pause.
    #[must_use]
    pub const fn quiescence_code(self) -> Option<&'static str> {
        let Self::Quiescent(reason) = self else {
            return None;
        };
        Some(match reason {
            AgentLoopQuiescence::FailedSteps => "failed_steps",
            AgentLoopQuiescence::ManualIntervention => "manual_intervention",
            AgentLoopQuiescence::UnverifiedCompletion => "unverified_completion",
            AgentLoopQuiescence::BlockedDependencies => "blocked_dependencies",
            AgentLoopQuiescence::WaitingDependencies => "waiting_dependencies",
            AgentLoopQuiescence::ModelTurnBudgetExhausted => "model_turn_budget_exhausted",
            AgentLoopQuiescence::ModelCallBudgetExhausted => "model_call_budget_exhausted",
            AgentLoopQuiescence::PlannedStepBudgetExhausted => "planned_step_budget_exhausted",
            AgentLoopQuiescence::ToolCallBudgetExhausted => "tool_call_budget_exhausted",
            AgentLoopQuiescence::ContextBudgetExceeded => "context_budget_exceeded",
            AgentLoopQuiescence::ContextInputLimitExceeded => "context_input_limit_exceeded",
            AgentLoopQuiescence::NoActionableWork => "no_actionable_work",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionReason {
    ApprovalDenied,
    AdmissionRejected,
    /// The Core rejected the untrusted proposal. The class is a Core verdict, never model text.
    ProposalRejected(ProposalRejection),
    MaterialRejected,
    /// The model call was rejected. The class is the same durable class the journal records.
    ModelRejected(ModelCallRejectionReason),
    /// A failed Step may have left an effect, so the Run stopped. The label is the value-free
    /// classification of that failure (ADR-0054), when one is known.
    FailedWork(Option<&'static str>),
}

impl RejectionReason {
    #[must_use]
    pub const fn invocation_diagnostic(self) -> Option<xgen_runtime::InvocationDiagnostic> {
        match self {
            Self::ProposalRejected(ProposalRejection::InvocationDiagnosed(diagnostic)) => {
                Some(diagnostic)
            }
            _ => None,
        }
    }

    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ApprovalDenied => "approval_denied",
            Self::AdmissionRejected => "admission_rejected",
            Self::ProposalRejected(rejection) => proposal_rejection_code(rejection),
            Self::MaterialRejected => "material_rejected",
            Self::ModelRejected(reason) => model_rejection_code(reason),
            Self::FailedWork(_) => "failed_work",
        }
    }

    /// Classification of the failed Step that stopped the Run.
    #[must_use]
    pub const fn failure_code(self) -> Option<&'static str> {
        match self {
            Self::FailedWork(code) => code,
            _ => None,
        }
    }
}

const fn model_rejection_code(reason: ModelCallRejectionReason) -> &'static str {
    match reason {
        ModelCallRejectionReason::PlannerInvalidResponse => {
            "model_rejected.planner_invalid_response"
        }
        ModelCallRejectionReason::ProviderLimit => "model_rejected.provider_limit",
        ModelCallRejectionReason::RequestTooLarge => "model_rejected.request_too_large",
        ModelCallRejectionReason::RateLimited => "model_rejected.rate_limited",
        ModelCallRejectionReason::OutputTruncated => "model_rejected.output_truncated",
        ModelCallRejectionReason::ProviderRejected => "model_rejected.provider_rejected",
        ModelCallRejectionReason::ProposalRejected => "model_rejected.proposal_rejected",
        ModelCallRejectionReason::MaterializationFailed => "model_rejected.materialization_failed",
        ModelCallRejectionReason::StaleHead => "model_rejected.stale_head",
    }
}

const fn proposal_rejection_code(rejection: ProposalRejection) -> &'static str {
    match rejection {
        ProposalRejection::EmptyPlan => "proposal_rejected.empty_plan",
        ProposalRejection::TooManySteps => "proposal_rejected.too_many_steps",
        ProposalRejection::TooManyEdges => "proposal_rejected.too_many_edges",
        ProposalRejection::ProposalTooLarge => "proposal_rejected.proposal_too_large",
        ProposalRejection::InvalidStepKey => "proposal_rejected.invalid_step_key",
        ProposalRejection::DuplicateStepKey => "proposal_rejected.duplicate_step_key",
        ProposalRejection::InvalidObjective => "proposal_rejected.invalid_objective",
        ProposalRejection::InvalidDependency => "proposal_rejected.invalid_dependency",
        ProposalRejection::DuplicateDependency => "proposal_rejected.duplicate_dependency",
        ProposalRejection::UnknownDependency => "proposal_rejected.unknown_dependency",
        ProposalRejection::BlockedExistingDependency => {
            "proposal_rejected.blocked_existing_dependency"
        }
        ProposalRejection::SelfDependency => "proposal_rejected.self_dependency",
        ProposalRejection::DependencyCycle => "proposal_rejected.dependency_cycle",
        ProposalRejection::CapabilityUnavailable => "proposal_rejected.capability_unavailable",
        ProposalRejection::CapabilityUnsupported => "proposal_rejected.capability_unsupported",
        ProposalRejection::InvocationInvalid | ProposalRejection::InvocationDiagnosed(_) => {
            "proposal_rejected.invocation_invalid"
        }
        ProposalRejection::DuplicateSemanticAction => "proposal_rejected.duplicate_semantic_action",
        ProposalRejection::RepeatedFinishedAction => "proposal_rejected.repeated_finished_action",
        ProposalRejection::PlannedStepBudgetExceeded => {
            "proposal_rejected.planned_step_budget_exceeded"
        }
        ProposalRejection::ToolCallBudgetExhausted => {
            "proposal_rejected.tool_call_budget_exhausted"
        }
        ProposalRejection::CompletionWithoutReceiptCompletedPlan => {
            "proposal_rejected.completion_without_receipt_completed_plan"
        }
        ProposalRejection::ConversationResponseWithPlan => {
            "proposal_rejected.conversation_response_with_plan"
        }
        ProposalRejection::InvalidCompletionSummary => {
            "proposal_rejected.invalid_completion_summary"
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryReason {
    /// A model call is durably Unknown. The class is the same value the journal records.
    ModelCallUnknown(ModelCallUnknownReason),
    EffectOutcomeUnknown,
}

impl RecoveryReason {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ModelCallUnknown(ModelCallUnknownReason::Timeout) => "model_call_unknown.timeout",
            Self::ModelCallUnknown(ModelCallUnknownReason::TransportUnavailable) => {
                "model_call_unknown.transport_unavailable"
            }
            Self::ModelCallUnknown(ModelCallUnknownReason::Interrupted) => {
                "model_call_unknown.interrupted"
            }
            Self::EffectOutcomeUnknown => "effect_outcome_unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicRunError {
    Configuration,
    ConfigurationMismatch {
        field: &'static str,
        changed_items: Vec<String>,
    },
    StateDirectoryPermissions(crate::StateDirectoryPermissions),
    Busy,
    Integrity,
    Internal,
}

/// Bounded offline recovery view, never a provider response or a completion claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelCallRecoveryReport {
    pub format_version: u32,
    pub run_id: String,
    pub journal_sequence: u64,
    pub journal_head_digest: String,
    pub active_call: Option<RecoveryModelCall>,
    pub lifecycle_configured: bool,
    pub reserved_calls: u32,
    pub max_model_calls: u32,
    pub settled_calls: u32,
    pub unknown_calls: u32,
    pub effect_recovery_required: bool,
    pub discarded_call_id: Option<String>,
}

/// Only a Core-generated identity and the durable closed status taxonomy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryModelCall {
    pub call_id: String,
    pub status: ModelCallStatus,
}

/// Inspect model-call recovery under the Run lease without changing journal state.
/// Does not resolve credentials, open the workspace, or invoke providers/tools.
///
/// # Errors
/// Returns a closed public error for an invalid layout, held lease, or corrupt state.
pub fn inspect_local_model_call(run_id: &str) -> Result<ModelCallRecoveryReport, PublicRunError> {
    local_model_call_recovery(run_id, None, None)
}

/// Explicitly stop accepting the exact active call's response. Never refunds a slot,
/// asserts non-delivery, retries a request, or resumes the Run.
///
/// # Errors
/// Also fails before mutation for a missing/stale call ID or a completed Run.
pub fn discard_local_model_call(
    run_id: &str,
    call_id: &str,
) -> Result<ModelCallRecoveryReport, PublicRunError> {
    local_model_call_recovery(run_id, Some(call_id), None)
}

/// Discard only if the verified journal still matches the host's inspected head.
/// The comparison and settlement both hold the same exclusive Run lease.
///
/// # Errors
/// Fails without mutation for a stale/malformed head, stale call, or held lease.
pub fn discard_local_model_call_at_head(
    run_id: &str,
    call_id: &str,
    expected_head: &str,
) -> Result<ModelCallRecoveryReport, PublicRunError> {
    local_model_call_recovery(run_id, Some(call_id), Some(expected_head))
}

fn local_model_call_recovery(
    run_id: &str,
    discard_call_id: Option<&str>,
    expected_head: Option<&str>,
) -> Result<ModelCallRecoveryReport, PublicRunError> {
    let state_root = discover_state_root().map_err(|_| PublicRunError::Configuration)?;
    let layout = RunLayout::existing(&state_root, run_id).map_err(map_layout_existing)?;
    let lease = acquire_lease(&layout, run_id)?;
    let manifest = layout
        .read_manifest()
        .map_err(|_| PublicRunError::Integrity)?;
    let store = SqliteRunStore::open_existing_read_only(layout.database_path())
        .map_err(|_| PublicRunError::Integrity)?;
    let mut state = store
        .load_current()
        .map_err(|_| PublicRunError::Integrity)?
        .ok_or(PublicRunError::Integrity)?;
    verify_manifest_state(&manifest, &state)?;
    // Compare under the native lease, before opening writable state. The verified
    // head is canonical; malformed input cannot match. Never drop this condition
    // and retry an unconditional discard on behalf of the caller.
    if expected_head.is_some_and(|head| head != state.journal_head_digest) {
        return Err(PublicRunError::Configuration);
    }
    let completed = load_offline_completion(&store, &state)?.is_some();
    if let Some(call_id) = discard_call_id {
        let active = state
            .agent_loop
            .as_ref()
            .and_then(|agent| agent.model_calls.as_ref())
            .and_then(|calls| calls.active_call.as_ref());
        if completed || active.is_none_or(|call| call.reservation.call_id() != call_id) {
            return Err(PublicRunError::Configuration);
        }
        drop(store);
        let mut store = reopen_writable_verified(&layout, &manifest, &state)?;
        let runtime = AgentLoop::with_model_call_budget(
            manifest
                .budget()
                .agent_loop()
                .map_err(|_| PublicRunError::Integrity)?,
            manifest
                .budget()
                .model_calls()
                .map_err(|_| PublicRunError::Integrity)?,
        );
        let tick = runtime
            .abandon_model_call(&mut store, &mut HostEventFactory, &lease, call_id)
            .map_err(|_| PublicRunError::Integrity)?;
        if !matches!(tick, AgentLoopTick::ModelCallAbandoned { .. }) {
            return Err(PublicRunError::Integrity);
        }
        state = store
            .load_current()
            .map_err(|_| PublicRunError::Integrity)?
            .ok_or(PublicRunError::Integrity)?;
    }
    let calls = state
        .agent_loop
        .as_ref()
        .and_then(|agent| agent.model_calls.as_ref());
    Ok(ModelCallRecoveryReport {
        format_version: 1,
        run_id: state.run_id.clone(),
        journal_sequence: state.journal_sequence,
        journal_head_digest: state.journal_head_digest.clone(),
        active_call: calls
            .and_then(|calls| calls.active_call.as_ref())
            .map(|call| RecoveryModelCall {
                call_id: call.reservation.call_id().to_owned(),
                status: call.status,
            }),
        lifecycle_configured: calls.is_some(),
        reserved_calls: calls.map_or(0, |calls| calls.reserved_calls),
        max_model_calls: manifest.budget().max_model_calls,
        settled_calls: calls.map_or(0, |calls| calls.settled_calls),
        unknown_calls: calls.map_or(0, |calls| calls.unknown_calls),
        effect_recovery_required: executing_step_id(&state).is_some()
            || has_effect_uncertainty(&state),
        discarded_call_id: discard_call_id.map(str::to_owned),
    })
}

impl PublicRunError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Configuration | Self::ConfigurationMismatch { .. } => "configuration_mismatch",
            Self::StateDirectoryPermissions(_) => "state_directory_permissions",
            Self::Busy => "run_busy",
            Self::Integrity => "run_integrity_failure",
            Self::Internal => "internal_safety_failure",
        }
    }

    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Configuration
            | Self::ConfigurationMismatch { .. }
            | Self::StateDirectoryPermissions(_) => 64,
            Self::Busy => 75,
            Self::Integrity | Self::Internal => 70,
        }
    }

    /// Explicit local diagnostics; quoted paths escape terminal controls and stay out of Debug.
    #[must_use]
    pub fn state_directory_details(&self) -> Option<String> {
        match self {
            Self::StateDirectoryPermissions(details) => Some(details.terminal_details()),
            _ => None,
        }
    }

    #[must_use]
    pub fn configuration_details(&self) -> Option<(&'static str, &[String], &'static str)> {
        match self {
            Self::ConfigurationMismatch {
                field,
                changed_items,
            } => Some((
                field,
                changed_items,
                match *field {
                    "workspace" => "Resume from the original workspace directory.",
                    "file_catalog" => {
                        "Restore the original --allow-file and --allow-dir selections."
                    }
                    "model_profile" => "Restore the original model profile and inference options.",
                    "http_bearer_overrides" => {
                        "Repeat the original --bearer-env-for CONNECTION=ENV_NAME references; token values may be rotated locally."
                    }
                    _ => {
                        "Restore the original executable selections, binaries and safe process environment; the binding cannot be overridden."
                    }
                },
            )),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum LocalReadCatalog {
    ExactFiles(AllowFileCatalog),
    Workspace(WorkspaceReadAuthorization),
}

impl LocalReadCatalog {
    fn build(
        workspace: &WorkspaceRoot,
        allow_files: &[String],
        allow_dirs: &[String],
    ) -> Result<Self, PublicRunError> {
        if allow_dirs.is_empty() {
            return AllowFileCatalog::new(&workspace.resolver(), allow_files)
                .map(Self::ExactFiles)
                .map_err(|_| PublicRunError::Configuration);
        }
        WorkspaceReadAuthorization::new(&workspace.resolver(), allow_files, allow_dirs)
            .map(Self::Workspace)
            .map_err(|_| PublicRunError::Configuration)
    }

    fn catalog_digest(&self) -> &str {
        match self {
            Self::ExactFiles(catalog) => catalog.catalog_digest(),
            Self::Workspace(authorization) => authorization.catalog_digest(),
        }
    }

    const fn workspace_discovery(&self) -> bool {
        matches!(self, Self::Workspace(_))
    }

    const fn workspace_authorization(&self) -> Option<&WorkspaceReadAuthorization> {
        match self {
            Self::ExactFiles(_) => None,
            Self::Workspace(authorization) => Some(authorization),
        }
    }
}

/// Create and drive a new one-workspace, read-text prototype Run.
///
/// # Errors
///
/// Returns only a fixed public failure class. Paths, provider bodies, and credentials are never
/// included in the returned value.
pub fn run_local(request: LocalRunRequest) -> Result<LocalCommandResult, PublicRunError> {
    run_local_with_started(request, |_| {})
}

/// Create and drive a new Run, announcing its durable identifier before provider I/O.
///
/// The callback runs only after the manifest and initial `RunCreated` event are durable. A caller
/// can therefore use the identifier for crash recovery without announcing a phantom Run.
///
/// # Errors
///
/// Returns only a fixed public failure class. Paths, provider bodies, and credentials are never
/// included in the returned value.
pub fn run_local_with_started<F>(
    request: LocalRunRequest,
    on_started: F,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce(&str),
{
    run_local_with_progress(request, on_started, |_| DriverProgressControl::Continue)
}

/// Create and drive a new Run while streaming only redacted durable-boundary progress.
///
/// The observer can request cooperative cancellation. Cancellation never fabricates an effect
/// result or replays an uncertain model/tool operation.
///
/// # Errors
///
/// Returns only a fixed public failure class. Paths, provider bodies, arguments, outputs, and
/// credentials are never included in progress or the returned error.
pub fn run_local_with_progress<F, O>(
    request: LocalRunRequest,
    on_started: F,
    on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce(&str),
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    let conversational = request.conversation_responses;
    run_local_composed(request, None, conversational, None, on_started, on_progress)
}

/// Start an isolated evaluation Run using the ordinary local tools and driver.
/// `None` selects the production reference; explicit limits select the shared evaluation profile.
/// This is not a CLI setting. Incomplete evaluation Runs require an evaluation-aware continuation.
/// # Errors
/// Returns the same fixed public failures as [`run_local_with_progress`].
pub fn run_local_with_evaluation_profile<F, O>(
    request: LocalRunRequest,
    step_limit: Option<EvaluationProposalStepLimit>,
    on_started: F,
    on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce(&str),
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    run_local_composed(request, None, false, step_limit, on_started, on_progress)
}

/// Create and drive a new Run with a reusable process snapshot and redacted durable progress.
///
/// `request.allow_executables` must be empty because the supplied session is the sole executable
/// catalog authority.
///
/// # Errors
///
/// Returns a fixed public failure class on invalid configuration, workspace mismatch, contention,
/// or corrupt state.
pub fn run_local_with_process_session_progress<F, O>(
    request: LocalRunRequest,
    process_session: &LocalProcessSession,
    on_started: F,
    on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce(&str),
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    run_local_composed(
        request,
        Some(process_session),
        false,
        None,
        on_started,
        on_progress,
    )
}

/// Start a REPL request with the distinct conversation-response contract enabled.
/// # Errors
/// Returns a fixed public failure class; all model/tool authorization remains unchanged.
pub fn run_interactive_with_process_session_progress<F, O>(
    request: LocalRunRequest,
    process_session: &LocalProcessSession,
    on_started: F,
    on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce(&str),
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    run_local_composed(
        request,
        Some(process_session),
        true,
        None,
        on_started,
        on_progress,
    )
}

#[allow(clippy::too_many_lines)] // Keep profile commitment, manifest creation, and driver setup together.
fn run_local_composed<F, O>(
    request: LocalRunRequest,
    process_session: Option<&LocalProcessSession>,
    conversation_responses: bool,
    evaluation_step_limit: Option<EvaluationProposalStepLimit>,
    on_started: F,
    mut on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce(&str),
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    validate_max_ticks(request.max_ticks)?;
    if process_session.is_some() && !request.allow_executables.is_empty() {
        return Err(PublicRunError::Configuration);
    }
    if request.allow_execute
        && process_session
            .and_then(|session| session.tooling.as_ref())
            .is_none()
        && request.allow_executables.is_empty()
    {
        return Err(PublicRunError::Configuration);
    }
    if !request.allow_remote_model_egress {
        return Ok(LocalCommandResult::Paused {
            run_id: None,
            reason: PauseReason::RemoteModelEgressConsentRequired,
        });
    }
    validate_goal(&request.goal)?;
    let capability_scope = crate::capability_scope::normalize(request.capabilities.clone())
        .map_err(|()| PublicRunError::Configuration)?;

    let workspace_id = WorkspaceId::new(WORKSPACE_ID).map_err(|_| PublicRunError::Internal)?;
    let workspace = WorkspaceRoot::open_ambient(&request.workspace, workspace_id.clone())
        .map_err(|_| PublicRunError::Configuration)?;
    let identity = workspace
        .physical_identity()
        .map_err(|_| PublicRunError::Configuration)?;
    let catalog = LocalReadCatalog::build(&workspace, &request.allow_files, &request.allow_dirs)?;
    let process = process_tooling(
        &request.workspace,
        identity.as_str(),
        &request.allow_executables,
        process_session,
    )?;
    if request.allow_execute && process.is_none() {
        return Err(PublicRunError::Configuration);
    }
    let discovery_snapshots = if catalog.workspace_discovery() {
        DiscoveryCatalog::discover().map_err(|()| PublicRunError::Configuration)?
    } else {
        graph_discovery::Snapshots::new()
    };
    let http_connections = crate::http_read::discover(&discovery_snapshots)
        .map_err(|()| PublicRunError::Configuration)?;
    let planning_constraints_required = catalog.workspace_discovery() || process.is_some();
    let config = planner_config(
        &request.base_url,
        &request.planner_id,
        &request.model,
        &request.tokenizer,
        request.inference_limits,
        request.request_options,
        planning_constraints_required,
    )?;
    let config = response_contract(config, conversation_responses)?;
    let config = if let Some(limit) = evaluation_step_limit {
        config
            .with_evaluation_proposal_step_limit(limit)
            .map_err(map_provider_config)?
    } else {
        config
    };
    validate_completion_catalog(
        request.completion_checks.as_deref(),
        process.as_ref(),
        capability_scope.as_deref(),
    )?;
    let config = final_response_contract(
        config,
        request.final_response_schema.as_ref(),
        request.completion_checks.as_deref(),
    )?;
    crate::http_read::validate_override_credentials(&request.bearer_env_for, &http_connections)
        .map_err(|()| PublicRunError::Configuration)?;
    let local_execution_profile_digest = execution_profile_with_discovery(
        &workspace,
        &catalog,
        process.as_ref(),
        &discovery_snapshots,
        &http_connections,
        &request.bearer_env_for,
        capability_scope.as_deref(),
    )?;
    let run_id = generate_run_id().map_err(|_| PublicRunError::Internal)?;
    let manifest = RunManifest::new(
        &run_id,
        &workspace_id,
        WORKSPACE_IDENTITY_PROFILE,
        identity.as_str(),
        config.planner_id(),
        config.model(),
        &request.tokenizer,
        config.request_profile_digest(),
        catalog.catalog_digest(),
        &local_execution_profile_digest,
        manifest_budget(planning_constraints_required, request.max_model_turns)?,
    )
    .map_err(|_| PublicRunError::Configuration)?;
    let manifest = manifest
        .with_capability_scope(capability_scope)
        .map_err(|_| PublicRunError::Configuration)?
        .with_tool_discovery_snapshots(discovery_snapshots)
        .map_err(|_| PublicRunError::Configuration)?
        .with_http_read_connections(http_connections)
        .map_err(|_| PublicRunError::Configuration)?
        .with_http_bearer_overrides(request.bearer_env_for.clone())
        .map_err(|_| PublicRunError::Configuration)?;
    let manifest = bind_manifest_options(manifest, process.as_ref(), conversation_responses)?
        .with_final_response_schema(request.final_response_schema)
        .map_err(|_| PublicRunError::Configuration)?
        .with_completion_checks(request.completion_checks)
        .map_err(|_| PublicRunError::Configuration)?;
    let planner = remote_planner(
        config,
        request.credential,
        &request.base_url,
        request.inference_limits,
    )?;
    let state_root = discover_state_root().map_err(|_| PublicRunError::Configuration)?;
    let layout = RunLayout::create(&state_root, manifest.run_id()).map_err(map_layout_create)?;
    layout
        .write_manifest(&manifest)
        .map_err(|_| PublicRunError::Integrity)?;
    if planning_constraints_required {
        RunMaterialCatalog::create(&layout.material_catalog_path(), manifest.run_id())
            .map_err(|_| PublicRunError::Integrity)?;
    }
    let lease = acquire_lease(&layout, manifest.run_id())?;
    let mut store =
        SqliteRunStore::create(layout.database_path()).map_err(|_| PublicRunError::Integrity)?;
    seed_run(&mut store, &manifest, request.goal)?;
    on_started(manifest.run_id());
    continue_incomplete(
        &mut store,
        &lease,
        &manifest,
        &workspace,
        Some(planner),
        catalog,
        process.as_ref(),
        &layout.material_catalog_path(),
        request.allow_read,
        request.allow_write,
        request.allow_execute,
        request.max_ticks,
        request.follow_ups,
        &mut on_progress,
    )
}

/// Resume a Run, first attempting provider-free durable completion replay.
///
/// # Errors
///
/// Returns a fixed public failure class on invalid configuration, contention, or corrupt state.
pub fn resume_local(request: LocalResumeRequest) -> Result<LocalCommandResult, PublicRunError> {
    resume_local_with_model_resolver(request, || Err(PublicRunError::Configuration))
}

/// Resume a Run while deferring CLI model-profile and credential resolution until a new remote
/// model call is actually required.
///
/// Completed replay and recovery-only outcomes return before invoking `resolve_model`, preserving
/// the provider-free offline replay contract.
///
/// # Errors
///
/// Returns a fixed public failure class on invalid configuration, deferred model resolution,
/// contention, or corrupt state.
#[allow(clippy::too_many_lines)]
pub fn resume_local_with_model_resolver<F>(
    request: LocalResumeRequest,
    resolve_model: F,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce() -> Result<ResolvedModelEndpoint, PublicRunError>,
{
    resume_local_with_model_resolver_and_progress(request, resolve_model, |_| {
        DriverProgressControl::Continue
    })
}

/// Resume a Run with deferred model resolution and redacted durable-boundary progress.
///
/// Completed offline replay and recovery-only outcomes still return before resolving credentials.
///
/// # Errors
///
/// Returns a fixed public failure class on invalid configuration, deferred model resolution,
/// contention, corrupt state, or observer-safe driver failure.
#[allow(clippy::too_many_lines)]
pub fn resume_local_with_model_resolver_and_progress<F, O>(
    request: LocalResumeRequest,
    resolve_model: F,
    on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce() -> Result<ResolvedModelEndpoint, PublicRunError>,
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    resume_local_composed(request, None, resolve_model, on_progress)
}

/// Resume a Run with a reusable process snapshot, deferred model resolution, and durable progress.
///
/// Offline completion and uncertainty recovery still return before inspecting the process session.
/// `request.allow_executables` must be empty because the session is the executable authority.
///
/// # Errors
///
/// Returns a fixed public failure class on invalid configuration, workspace/session mismatch,
/// deferred model resolution, contention, or corrupt state.
pub fn resume_local_with_process_session_and_model_resolver_progress<F, O>(
    request: LocalResumeRequest,
    process_session: &LocalProcessSession,
    resolve_model: F,
    on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce() -> Result<ResolvedModelEndpoint, PublicRunError>,
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    resume_local_composed(request, Some(process_session), resolve_model, on_progress)
}

#[allow(clippy::too_many_lines)]
fn resume_local_composed<F, O>(
    request: LocalResumeRequest,
    process_session: Option<&LocalProcessSession>,
    resolve_model: F,
    mut on_progress: O,
) -> Result<LocalCommandResult, PublicRunError>
where
    F: FnOnce() -> Result<ResolvedModelEndpoint, PublicRunError>,
    O: FnMut(DriverProgress) -> DriverProgressControl,
{
    validate_max_ticks(request.max_ticks)?;
    let state_root = discover_state_root().map_err(|_| PublicRunError::Configuration)?;
    let layout = RunLayout::existing(&state_root, &request.run_id).map_err(map_layout_existing)?;
    let lease = acquire_lease(&layout, &request.run_id)?;
    let manifest = layout
        .read_manifest()
        .map_err(|_| PublicRunError::Integrity)?;
    let store = SqliteRunStore::open_existing_read_only(layout.database_path())
        .map_err(|_| PublicRunError::Integrity)?;
    let state = store
        .load_current()
        .map_err(|_| PublicRunError::Integrity)?
        .ok_or(PublicRunError::Integrity)?;
    verify_manifest_state(&manifest, &state)?;

    if let Some(output) = load_offline_completion(&store, &state)? {
        return Ok(final_output_result(state.run_id, &output));
    }
    if let Some(reason) = unknown_model_call_reason(&state) {
        return Ok(LocalCommandResult::RecoveryRequired {
            run_id: state.run_id,
            reason: RecoveryReason::ModelCallUnknown(reason),
        });
    }
    if has_reserved_model_call(&state) {
        drop(store);
        let mut store = reopen_writable_verified(&layout, &manifest, &state)?;
        mark_reserved_model_call_unknown(&mut store, &lease, &manifest)?;
        // A reservation found without its outcome after a process boundary is Interrupted.
        return Ok(LocalCommandResult::RecoveryRequired {
            run_id: state.run_id,
            reason: RecoveryReason::ModelCallUnknown(ModelCallUnknownReason::Interrupted),
        });
    }
    if let Some(step_id) = executing_step_id(&state) {
        drop(store);
        let mut store = reopen_writable_verified(&layout, &manifest, &state)?;
        mark_executing_effect_unknown(&mut store, &lease, &step_id)?;
        return Ok(LocalCommandResult::RecoveryRequired {
            run_id: state.run_id,
            reason: RecoveryReason::EffectOutcomeUnknown,
        });
    }
    if has_effect_uncertainty(&state) {
        return Ok(LocalCommandResult::RecoveryRequired {
            run_id: state.run_id,
            reason: RecoveryReason::EffectOutcomeUnknown,
        });
    }
    let local_action_available = derive_frontier(&state)
        .map_err(|_| PublicRunError::Integrity)?
        .next_action()
        .is_some();
    if !request.allow_remote_model_egress && !local_action_available {
        return Ok(LocalCommandResult::Paused {
            run_id: Some(state.run_id),
            reason: PauseReason::RemoteModelEgressConsentRequired,
        });
    }

    if &request.bearer_env_for != manifest.http_bearer_overrides() {
        return Err(PublicRunError::ConfigurationMismatch {
            field: "http_bearer_overrides",
            changed_items: Vec::new(),
        });
    }
    crate::http_read::validate_override_credentials(
        &request.bearer_env_for,
        manifest.http_read_connections(),
    )
    .map_err(|()| PublicRunError::Configuration)?;
    let workspace_path = request.workspace.ok_or(PublicRunError::Configuration)?;
    let workspace = WorkspaceRoot::open_ambient(
        &workspace_path,
        manifest
            .workspace_id()
            .map_err(|_| PublicRunError::Integrity)?,
    )
    .map_err(|_| PublicRunError::Configuration)?;
    let identity = workspace
        .physical_identity()
        .map_err(|_| PublicRunError::Configuration)?;
    if manifest.workspace_identity_profile() != WORKSPACE_IDENTITY_PROFILE
        || manifest.workspace_identity_digest() != identity.as_str()
    {
        return Err(PublicRunError::ConfigurationMismatch {
            field: "workspace",
            changed_items: Vec::new(),
        });
    }
    let catalog = LocalReadCatalog::build(&workspace, &request.allow_files, &request.allow_dirs)?;
    if process_session.is_some() && !request.allow_executables.is_empty() {
        return Err(PublicRunError::Configuration);
    }
    let process = process_tooling(
        &workspace_path,
        identity.as_str(),
        &request.allow_executables,
        process_session,
    )?;
    if request.allow_execute && process.is_none() {
        return Err(PublicRunError::Configuration);
    }
    if manifest.allow_file_catalog_digest() != catalog.catalog_digest() {
        return Err(PublicRunError::ConfigurationMismatch {
            field: "file_catalog",
            changed_items: Vec::new(),
        });
    }
    if manifest.local_execution_profile_digest()
        != execution_profile_with_discovery(
            &workspace,
            &catalog,
            process.as_ref(),
            manifest.tool_discovery_snapshots(),
            manifest.http_read_connections(),
            manifest.http_bearer_overrides(),
            manifest.capability_scope(),
        )?
    {
        let current = process
            .as_ref()
            .map(|p| p.workspace().diagnostic_fingerprints())
            .unwrap_or_default();
        let changed_items = manifest
            .process_fingerprints()
            .map(|previous| {
                previous
                    .keys()
                    .chain(current.keys())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .filter(|key| previous.get(*key) != current.get(*key))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        return Err(PublicRunError::ConfigurationMismatch {
            field: "execution_profile",
            changed_items,
        });
    }
    let current_connections = crate::http_read::discover(manifest.tool_discovery_snapshots())
        .map_err(|()| PublicRunError::Configuration)?;
    if manifest
        .http_read_connections()
        .iter()
        .any(|(name, connection)| current_connections.get(name) != Some(connection))
    {
        return Err(PublicRunError::ConfigurationMismatch {
            field: "http_connections",
            changed_items: Vec::new(),
        });
    }
    if !manifest.remote_model_egress() {
        return Err(PublicRunError::Configuration);
    }
    let planner = if request.allow_remote_model_egress {
        let resolved = match request.base_url.as_ref() {
            Some(base_url) => ResolvedModelEndpoint {
                base_url: base_url.clone(),
                credential: request.credential.clone(),
                inference_limits: request.inference_limits,
                request_options: request.request_options,
            },
            None => resolve_model()?,
        };
        let config = planner_config(
            &resolved.base_url,
            manifest.planner_id(),
            manifest.model(),
            manifest.tokenizer(),
            resolved.inference_limits,
            resolved.request_options,
            catalog.workspace_discovery() || process.is_some(),
        )?;
        let config = response_contract(config, manifest.conversation_responses())?;
        validate_completion_catalog(
            manifest.completion_checks(),
            process.as_ref(),
            manifest.capability_scope(),
        )?;
        let config = final_response_contract(
            config,
            manifest.final_response_schema(),
            manifest.completion_checks(),
        )?;
        if manifest.request_profile_digest() != config.request_profile_digest() {
            return Err(PublicRunError::ConfigurationMismatch {
                field: "model_profile",
                changed_items: Vec::new(),
            });
        }
        Some(remote_planner(
            config,
            resolved.credential,
            &resolved.base_url,
            resolved.inference_limits,
        )?)
    } else {
        None
    };
    drop(store);
    let mut store = reopen_writable_verified(&layout, &manifest, &state)?;
    continue_incomplete(
        &mut store,
        &lease,
        &manifest,
        &workspace,
        planner,
        catalog,
        process.as_ref(),
        &layout.material_catalog_path(),
        request.allow_read,
        request.allow_write,
        request.allow_execute,
        request.max_ticks,
        request.follow_ups,
        &mut on_progress,
    )
}

fn process_tooling(
    workspace_path: &Path,
    workspace_identity: &str,
    executable_specifications: &[String],
    process_session: Option<&LocalProcessSession>,
) -> Result<Option<ProcessTooling>, PublicRunError> {
    if let Some(process_session) = process_session {
        if process_session.workspace_identity != workspace_identity {
            return Err(PublicRunError::Configuration);
        }
        return Ok(process_session.tooling.clone());
    }
    ProcessTooling::build(workspace_path, WORKSPACE_ID, executable_specifications)
        .map_err(|_| PublicRunError::Configuration)
}

fn reopen_writable_verified(
    layout: &RunLayout,
    manifest: &RunManifest,
    preflight_state: &RunState,
) -> Result<SqliteRunStore, PublicRunError> {
    let store = SqliteRunStore::open_existing(layout.database_path())
        .map_err(|_| PublicRunError::Integrity)?;
    let reopened_state = store
        .load_current()
        .map_err(|_| PublicRunError::Integrity)?
        .ok_or(PublicRunError::Integrity)?;
    verify_manifest_state(manifest, &reopened_state)?;
    if reopened_state != *preflight_state {
        return Err(PublicRunError::Integrity);
    }
    Ok(store)
}

enum LocalReadMaterializer {
    ExactFiles(AllowFileCatalog),
    Workspace(WorkspaceReadMaterializer),
}

impl PlanMaterializer for LocalReadMaterializer {
    fn materialize(
        &mut self,
        request: PlanMaterializationRequest<'_>,
    ) -> Result<ReconstructableMaterialReference, PlanMaterializerFailure> {
        match self {
            Self::ExactFiles(materializer) => materializer.materialize(request),
            Self::Workspace(materializer) => materializer.materialize(request),
        }
    }

    fn planned_arguments(
        &self,
        step_id: &str,
        capability: &CapabilityRef,
        reference: &ReconstructableMaterialReference,
        material_digest: &str,
    ) -> Option<serde_json::Value> {
        match self {
            Self::ExactFiles(_) => None,
            Self::Workspace(materializer) => {
                materializer.planned_arguments(step_id, capability, reference, material_digest)
            }
        }
    }
}

struct LocalMaterializer {
    discovery: Option<DiscoveryMaterial>,
    filesystem: LocalReadMaterializer,
    process: Option<ProcessMaterializer>,
}

impl PlanMaterializer for LocalMaterializer {
    fn materialize(
        &mut self,
        request: PlanMaterializationRequest<'_>,
    ) -> Result<ReconstructableMaterialReference, PlanMaterializerFailure> {
        if matches!(
            request.capability().capability_id.as_str(),
            graph_discovery::SEARCH | graph_discovery::DESCRIBE | crate::http_read::READ
        ) {
            return self
                .discovery
                .as_mut()
                .ok_or(PlanMaterializerFailure::Rejected)?
                .materialize(request);
        }
        if (request.capability().capability_id == PROCESS_EXECUTE_CAPABILITY_ID
            && request.capability().contract_version == PROCESS_EXECUTE_CONTRACT_VERSION)
            || (request.capability().capability_id == WEB_SEARCH_CAPABILITY_ID
                && request.capability().contract_version == WEB_SEARCH_CONTRACT_VERSION)
            || (TerminalOperation::from_capability(&request.capability().capability_id).is_some()
                && request.capability().contract_version == TERMINAL_VERSION)
        {
            return self
                .process
                .as_mut()
                .ok_or(PlanMaterializerFailure::Rejected)?
                .materialize(request);
        }
        self.filesystem.materialize(request)
    }

    fn planned_arguments(
        &self,
        step_id: &str,
        capability: &CapabilityRef,
        reference: &ReconstructableMaterialReference,
        material_digest: &str,
    ) -> Option<serde_json::Value> {
        if (capability.capability_id == PROCESS_EXECUTE_CAPABILITY_ID
            && capability.contract_version == PROCESS_EXECUTE_CONTRACT_VERSION)
            || (capability.capability_id == WEB_SEARCH_CAPABILITY_ID
                && capability.contract_version == WEB_SEARCH_CONTRACT_VERSION)
            || (TerminalOperation::from_capability(&capability.capability_id).is_some()
                && capability.contract_version == TERMINAL_VERSION)
        {
            return self.process.as_ref()?.planned_arguments(
                step_id,
                capability,
                reference,
                material_digest,
            );
        }
        self.filesystem
            .planned_arguments(step_id, capability, reference, material_digest)
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn continue_incomplete(
    store: &mut SqliteRunStore,
    lease: &LocalRunLease,
    manifest: &RunManifest,
    workspace: &WorkspaceRoot,
    planner: Option<OpenAiPlanner>,
    catalog: LocalReadCatalog,
    process: Option<&ProcessTooling>,
    material_catalog_path: &Path,
    allow_read: bool,
    allow_write: bool,
    allow_execute: bool,
    max_ticks: u32,
    follow_ups: Option<FollowUpInbox>,
    on_progress: &mut impl FnMut(DriverProgress) -> DriverProgressControl,
) -> Result<LocalCommandResult, PublicRunError> {
    let command_process = process.map(ProcessTooling::with_fresh_terminal_sessions);
    let process = command_process.as_ref();
    let model_egress_allowed = planner.is_some();
    let provider_rejection = Arc::new(Mutex::new(None));
    let mut planner = if let Some(planner) = planner {
        let usage_path = material_catalog_path.with_file_name("usage.sqlite3");
        let slot = Arc::clone(&provider_rejection);
        let planner = planner.with_rejection_observer(move |rejection| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(rejection);
            }
        });
        let planner = if let Ok(mut usage_store) = crate::usage::UsageStore::open(&usage_path) {
            planner.with_usage_observer(move |observation| {
                if usage_store.record(&observation).is_err() {
                    eprintln!("XGEN_USAGE warning=record_unavailable");
                }
            })
        } else {
            eprintln!("XGEN_USAGE warning=store_unavailable");
            planner
        };
        let planner: Box<dyn PlannerPort> = if manifest.final_response_schema().is_some() {
            Box::new(
                crate::final_response::ReceiptReportPlanner::new(
                    planner,
                    &material_catalog_path.with_file_name("run.sqlite3"),
                    material_catalog_path,
                    manifest.run_id(),
                    manifest.completion_checks(),
                )
                .map_err(|()| PublicRunError::Integrity)?,
            )
        } else {
            Box::new(planner)
        };
        LocalPlanner::Remote(planner)
    } else {
        LocalPlanner::Disabled {
            planner_id: manifest.planner_id().to_owned(),
            request_profile_digest: manifest.request_profile_digest().to_owned(),
        }
    };
    let LocalToolProduct {
        mut capabilities,
        mut adapters,
        mut verifiers,
        mut route,
    } = local_tool_product(workspace, &catalog, process)?;
    let discovery = DiscoveryCatalog::saved(manifest.tool_discovery_snapshots().clone())
        .and_then(|catalog| catalog.with_connections(manifest.http_read_connections().clone()))
        .and_then(|catalog| catalog.with_bearer_overrides(manifest.http_bearer_overrides().clone()))
        .map_err(|()| PublicRunError::Integrity)?;
    let search_offered = manifest
        .capability_scope()
        .is_none_or(|ids| ids.iter().any(|id| id == graph_discovery::SEARCH));
    let discovery = if discovery.is_empty() || !search_offered {
        discovery
    } else {
        let goal = store
            .load_current()
            .map_err(|_| PublicRunError::Integrity)?
            .ok_or(PublicRunError::Integrity)?
            .goal;
        discovery.with_request_language(&goal)
    };
    register_discovery(
        &discovery,
        &mut capabilities,
        &mut adapters,
        &mut verifiers,
        &mut route,
    )?;
    capabilities = crate::capability_scope::apply(capabilities, manifest.capability_scope())
        .map_err(|()| PublicRunError::Configuration)?;
    let offered = |id: &str| {
        capabilities
            .definitions()
            .any(|definition| definition.metadata.id == id)
    };
    let offered_scope = |scopes: &[&str]| {
        capabilities.definitions().any(|definition| {
            definition
                .spec
                .effect
                .resource_selectors
                .iter()
                .any(|selector| scopes.contains(&selector.scope.as_str()))
        })
    };
    let filesystem_offered = offered_scope(&[FILESYSTEM_READ_SCOPE, FILESYSTEM_WRITE_SCOPE]);
    let mut planning_constraints = catalog
        .workspace_authorization()
        .filter(|_| filesystem_offered)
        .map(|authorization| {
            let hint = if manifest.capability_scope().is_some() {
                authorization.scoped_planner_scope_hint()
            } else {
                authorization.planner_scope_hint().to_owned()
            };
            PlanningConstraint::new("workspace.fs-scope", hint)
        })
        .transpose()
        .map_err(|_| PublicRunError::Internal)?
        .into_iter()
        .collect::<Vec<_>>();
    if !discovery.is_empty()
        && let Some(hint) = discovery.hint_for_capabilities(
            offered(graph_discovery::SEARCH),
            offered(graph_discovery::DESCRIBE),
        )
    {
        planning_constraints.push(
            PlanningConstraint::new("tools.discovery-snapshots", hint)
                .map_err(|_| PublicRunError::Internal)?,
        );
    }
    if discovery.has_connections() && offered(crate::http_read::READ) {
        let hint = if offered(graph_discovery::DESCRIBE) {
            "Host-approved read connections are available through xgen.http/read. First describe the tool, check http_read.supported, use its exact contract_digest as contractDigest, and pass parameters.path and parameters.query. For explicitly host-approved POST reads, also pass body according to http_read.request_body. A successful HTTP Receipt and schema-valid body are required before claiming API results. Credentials are resolved only by the host."
        } else {
            "Host-approved read connections are available through xgen.http/read. This Run does not offer describe: use an exact host-supplied tool contract and contractDigest, or report the missing prerequisite; never guess. Pass parameters.path and parameters.query and, for host-approved POST reads, the specified body. A successful HTTP Receipt and schema-valid body are required before claiming API results. Credentials are resolved only by the host."
        };
        planning_constraints.push(
            PlanningConstraint::new("http.read-connections", hint)
                .map_err(|_| PublicRunError::Internal)?,
        );
    }
    if let Some(process) = process
        && offered_scope(&[PROCESS_EXECUTE_SCOPE, WEB_SEARCH_SCOPE, TERMINAL_SCOPE])
    {
        planning_constraints.push(
            PlanningConstraint::new(
                "process.executable-catalog",
                process
                    .authorization()
                    .scoped_planner_scope_hint(offered(PROCESS_EXECUTE_CAPABILITY_ID)),
            )
            .map_err(|_| PublicRunError::Internal)?,
        );
    }
    if manifest.capability_scope().is_some() && (catalog.workspace_discovery() || process.is_some())
    {
        planning_constraints.push(
            PlanningConstraint::new("run.capability-scope", "Use only the capabilities offered in this Run's catalog. Report missing prerequisites; capability selection does not grant permission.")
                .map_err(|_| PublicRunError::Internal)?,
        );
    }
    let resolver = LocalResourceResolver {
        discovery: discovery.clone(),
        filesystem: workspace.resolver(),
        process: process.map(|process| process.workspace().resolver()),
        web_search_enabled: process
            .is_some_and(|process| process.authorization().web_search_enabled()),
    };
    let mut providers = MaterialProviderRegistry::new();
    let (filesystem_materializer, approval_catalog) = match catalog {
        LocalReadCatalog::ExactFiles(catalog) => {
            let materializer = LocalReadMaterializer::ExactFiles(catalog.clone());
            providers
                .register(ALLOW_FILE_PROVIDER_ID, catalog.clone())
                .map_err(|_| PublicRunError::Internal)?;
            (materializer, ApprovalCatalog::ExactFiles(catalog))
        }
        LocalReadCatalog::Workspace(authorization) => {
            let materializer_catalog =
                RunMaterialCatalog::open_existing(material_catalog_path, manifest.run_id())
                    .map_err(|_| PublicRunError::Integrity)?;
            let provider_catalog =
                RunMaterialCatalog::open_existing(material_catalog_path, manifest.run_id())
                    .map_err(|_| PublicRunError::Integrity)?;
            let materializer = LocalReadMaterializer::Workspace(WorkspaceReadMaterializer::new(
                authorization.clone(),
                materializer_catalog,
            ));
            providers
                .register(
                    WORKSPACE_READ_MATERIAL_PROVIDER_ID,
                    WorkspaceReadMaterialProvider::new(authorization.clone(), provider_catalog),
                )
                .map_err(|_| PublicRunError::Internal)?;
            (materializer, ApprovalCatalog::Workspace(authorization))
        }
    };
    let process_materializer = if let Some(process) = process {
        let materializer_catalog =
            RunMaterialCatalog::open_existing(material_catalog_path, manifest.run_id())
                .map_err(|_| PublicRunError::Integrity)?;
        let provider_catalog =
            RunMaterialCatalog::open_existing(material_catalog_path, manifest.run_id())
                .map_err(|_| PublicRunError::Integrity)?;
        providers
            .register(
                PROCESS_MATERIAL_PROVIDER_ID,
                ProcessMaterialProvider::new(process.workspace().clone(), provider_catalog),
            )
            .map_err(|_| PublicRunError::Internal)?;
        Some(ProcessMaterializer::new(
            process.workspace().clone(),
            materializer_catalog,
        ))
    } else {
        None
    };
    let discovery_materializer = if discovery.is_empty() {
        None
    } else {
        providers
            .register(
                graph_discovery::PROVIDER,
                DiscoveryMaterial {
                    discovery: discovery.clone(),
                    catalog: RunMaterialCatalog::open_existing(
                        material_catalog_path,
                        manifest.run_id(),
                    )
                    .map_err(|_| PublicRunError::Integrity)?,
                },
            )
            .map_err(|_| PublicRunError::Internal)?;
        Some(DiscoveryMaterial {
            discovery: discovery.clone(),
            catalog: RunMaterialCatalog::open_existing(material_catalog_path, manifest.run_id())
                .map_err(|_| PublicRunError::Integrity)?,
        })
    };
    let mut materializer = LocalMaterializer {
        discovery: discovery_materializer,
        filesystem: filesystem_materializer,
        process: process_materializer,
    };
    let mut approvals = ExplicitLocalApproval {
        allow_read,
        allow_write,
        allow_execute,
        run_id: manifest.run_id().to_owned(),
        catalog: approval_catalog,
        process: process.map(|process| process.authorization().clone()),
        discovery: discovery.clone(),
    };
    let mut events = HostEventFactory;
    let mut loop_runtime = AgentLoop::with_model_call_budget(
        manifest
            .budget()
            .agent_loop()
            .map_err(|_| PublicRunError::Integrity)?,
        manifest
            .budget()
            .model_calls()
            .map_err(|_| PublicRunError::Integrity)?,
    );
    if !planning_constraints.is_empty() {
        loop_runtime = loop_runtime
            .with_planning_constraints(planning_constraints)
            .map_err(|_| PublicRunError::Internal)?;
    }
    let mut driver = RunDriver::new(
        loop_runtime,
        NonZeroU32::new(max_ticks).ok_or(PublicRunError::Configuration)?,
    );
    if let Some(inbox) = follow_ups {
        driver = driver.with_follow_ups(inbox);
    }
    let Ok(outcome) = driver.drive_until_pause_with_model_egress_observed(
        store,
        &mut events,
        lease,
        &capabilities,
        &resolver,
        &mut planner,
        &mut materializer,
        &mut providers,
        &mut adapters,
        &mut verifiers,
        &mut route,
        &mut approvals,
        model_egress_allowed,
        on_progress,
    ) else {
        return classify_durable_boundary_after_driver_error(store, manifest);
    };
    let result = map_driver_outcome(manifest.run_id(), outcome)?;
    let result = with_provider_rejection(result, &provider_rejection);
    Ok(with_blocking_failure_code(result, store))
}

/// Recovery hint matched to a provider refusal. The class alone cannot tell a bad key from an
/// unknown model, so this reads the HTTP status the provider answered with.
#[must_use]
pub const fn provider_rejection_hint(rejection: &ProviderRejection) -> &'static str {
    match rejection.status() {
        401 | 403 => {
            "The provider refused the API key. Run xgen model setup --name PROFILE to enter a new key locally (xgen model list shows profile names); never paste keys into chat."
        }
        404 => {
            "Check that the profile names an exact model ID the endpoint advertises: xgen model check --profile PROFILE."
        }
        429 => {
            "Wait for the provider's rate limit or check quota and billing, then continue the Run."
        }
        _ => {
            "Follow the provider's message above. If it names a parameter or format, check the profile's request options with xgen model setup --help, then run xgen model check --compatibility."
        }
    }
}

/// Attach what the provider said when a model call ended the Run with a provider-side refusal.
fn with_provider_rejection(
    result: LocalCommandResult,
    slot: &Arc<Mutex<Option<ProviderRejection>>>,
) -> LocalCommandResult {
    let rejection = slot.lock().ok().and_then(|mut slot| slot.take());
    match result {
        LocalCommandResult::Rejected {
            run_id,
            reason:
                reason @ RejectionReason::ModelRejected(
                    ModelCallRejectionReason::ProviderRejected
                    | ModelCallRejectionReason::RequestTooLarge
                    | ModelCallRejectionReason::RateLimited
                    | ModelCallRejectionReason::ProviderLimit,
                ),
            provider: None,
        } => LocalCommandResult::Rejected {
            run_id,
            reason,
            provider: rejection,
        },
        other => other,
    }
}

/// Attach the failure label of the Step that stopped the Run. Settled failures never stop a Run
/// (ADR-0052, ADR-0055), so the blocking Step is a failed Step that is not settled.
fn with_blocking_failure_code(
    result: LocalCommandResult,
    store: &SqliteRunStore,
) -> LocalCommandResult {
    let LocalCommandResult::Rejected {
        run_id,
        reason: RejectionReason::FailedWork(None),
        provider,
    } = result
    else {
        return result;
    };
    let code = store.load_current().ok().flatten().and_then(|state| {
        state.steps.values().find_map(|step| {
            (step.status == StepStatus::Failed && !step.failure_is_settled())
                .then(|| step.failure_label())
                .flatten()
        })
    });
    LocalCommandResult::Rejected {
        run_id,
        reason: RejectionReason::FailedWork(code),
        provider,
    }
}

fn classify_durable_boundary_after_driver_error(
    store: &SqliteRunStore,
    manifest: &RunManifest,
) -> Result<LocalCommandResult, PublicRunError> {
    let state = store
        .load_current()
        .map_err(|_| PublicRunError::Integrity)?
        .ok_or(PublicRunError::Integrity)?;
    verify_manifest_state(manifest, &state)?;
    let reason = if let Some(reason) = unknown_model_call_reason(&state) {
        Some(RecoveryReason::ModelCallUnknown(reason))
    } else if has_reserved_model_call(&state) {
        Some(RecoveryReason::ModelCallUnknown(
            ModelCallUnknownReason::Interrupted,
        ))
    } else if executing_step_id(&state).is_some() || has_effect_uncertainty(&state) {
        Some(RecoveryReason::EffectOutcomeUnknown)
    } else {
        None
    };
    reason.map_or(Err(PublicRunError::Internal), |reason| {
        Ok(LocalCommandResult::RecoveryRequired {
            run_id: state.run_id,
            reason,
        })
    })
}

enum LocalPlanner {
    Remote(Box<dyn PlannerPort>),
    Disabled {
        planner_id: String,
        request_profile_digest: String,
    },
}

impl PlannerPort for LocalPlanner {
    fn planner_id(&self) -> &str {
        match self {
            Self::Remote(planner) => planner.planner_id(),
            Self::Disabled { planner_id, .. } => planner_id,
        }
    }

    fn max_context_bytes(&self) -> Option<u64> {
        match self {
            Self::Remote(planner) => planner.max_context_bytes(),
            Self::Disabled { .. } => None,
        }
    }

    fn request_profile_digest(&self) -> &str {
        match self {
            Self::Remote(planner) => planner.request_profile_digest(),
            Self::Disabled {
                request_profile_digest,
                ..
            } => request_profile_digest,
        }
    }

    fn plan(
        &mut self,
        request: &PlannerCallRequest<'_>,
    ) -> Result<PlanProposal, PlannerPortFailure> {
        match self {
            Self::Remote(planner) => planner.plan(request),
            Self::Disabled { .. } => Err(PlannerPortFailure::Unavailable),
        }
    }
}

fn load_offline_completion(
    store: &SqliteRunStore,
    state: &RunState,
) -> Result<Option<CompletionOutputRecord>, PublicRunError> {
    let Some(candidate) = state
        .agent_loop
        .as_ref()
        .and_then(|agent| agent.completion_candidate.as_ref())
    else {
        return Ok(None);
    };
    let expected_record_digest = candidate
        .completion_output_record_digest
        .as_deref()
        .ok_or(PublicRunError::Integrity)?;
    let output = store
        .load_completion_output(ExpectedHead::from_state(state), &candidate.candidate_id)
        .map_err(|_| PublicRunError::Integrity)?
        .ok_or(PublicRunError::Integrity)?;
    let decision = output.decision().map_err(|_| PublicRunError::Integrity)?;
    output
        .verify_for(
            &state.run_id,
            &decision,
            &candidate.candidate_id,
            &candidate.summary_digest,
        )
        .map_err(|_| PublicRunError::Integrity)?;
    if output.record_digest() != expected_record_digest
        || output.response_kind() != candidate.response_kind
        || output.context_digest() != candidate.context_digest
        || output.proposal_digest() != candidate.proposal_digest
    {
        return Err(PublicRunError::Integrity);
    }
    Ok(Some(output))
}

fn seed_run(
    store: &mut SqliteRunStore,
    manifest: &RunManifest,
    goal: String,
) -> Result<(), PublicRunError> {
    let recorded_at = now_rfc3339()?;
    store
        .append(
            ExpectedHead::Empty,
            RunEvent {
                event_id: format!("event-{}-1", manifest.run_id()),
                run_id: manifest.run_id().to_owned(),
                authority: manifest.authority(),
                authority_epoch: 1,
                recorded_at,
                body: RunEventBody::RunCreated { goal },
            },
        )
        .map_err(|_| PublicRunError::Integrity)?;
    Ok(())
}

fn verify_manifest_state(manifest: &RunManifest, state: &RunState) -> Result<(), PublicRunError> {
    manifest.verify().map_err(|_| PublicRunError::Integrity)?;
    if state.run_id != manifest.run_id()
        || state.authority != manifest.authority()
        || state.authority_epoch != 1
    {
        return Err(PublicRunError::Integrity);
    }
    if let Some(agent) = &state.agent_loop {
        if agent.budget
            != manifest
                .budget()
                .agent_loop()
                .map_err(|_| PublicRunError::Integrity)?
        {
            return Err(PublicRunError::Integrity);
        }
        if let Some(model_calls) = &agent.model_calls
            && model_calls.budget
                != manifest
                    .budget()
                    .model_calls()
                    .map_err(|_| PublicRunError::Integrity)?
        {
            return Err(PublicRunError::Integrity);
        }
    }
    Ok(())
}

/// The durable Unknown class of the active model call, if any.
fn unknown_model_call_reason(state: &RunState) -> Option<ModelCallUnknownReason> {
    state
        .agent_loop
        .as_ref()
        .and_then(|agent| agent.model_calls.as_ref())
        .and_then(|lifecycle| lifecycle.active_call.as_ref())
        .and_then(|call| match call.status {
            ModelCallStatus::Unknown { reason } => Some(reason),
            ModelCallStatus::Reserved => None,
        })
}

fn has_reserved_model_call(state: &RunState) -> bool {
    state
        .agent_loop
        .as_ref()
        .and_then(|agent| agent.model_calls.as_ref())
        .and_then(|lifecycle| lifecycle.active_call.as_ref())
        .is_some_and(|call| matches!(call.status, ModelCallStatus::Reserved))
}

fn executing_step_id(state: &RunState) -> Option<String> {
    state
        .steps
        .values()
        .find(|step| step.status == StepStatus::Executing)
        .map(|step| step.step_id.clone())
}

fn has_effect_uncertainty(state: &RunState) -> bool {
    state.steps.values().any(|step| {
        matches!(
            step.status,
            StepStatus::EffectUnknown | StepStatus::Reconciling | StepStatus::ManualRequired
        )
    })
}

fn mark_executing_effect_unknown(
    store: &mut SqliteRunStore,
    lease: &LocalRunLease,
    step_id: &str,
) -> Result<(), PublicRunError> {
    let capabilities = CapabilityRegistry::new();
    let mut adapters = EffectAdapterRegistry::new();
    DirectExecutor::new()
        .drive_step(
            store,
            &mut HostEventFactory,
            lease,
            &capabilities,
            &mut adapters,
            step_id,
            None,
        )
        .map_err(|_| PublicRunError::Integrity)?;
    let state = store
        .load_current()
        .map_err(|_| PublicRunError::Integrity)?
        .ok_or(PublicRunError::Integrity)?;
    if state.steps.get(step_id).map(|step| step.status) != Some(StepStatus::EffectUnknown) {
        return Err(PublicRunError::Integrity);
    }
    Ok(())
}

fn mark_reserved_model_call_unknown(
    store: &mut SqliteRunStore,
    lease: &LocalRunLease,
    manifest: &RunManifest,
) -> Result<(), PublicRunError> {
    let runtime = AgentLoop::with_model_call_budget(
        manifest
            .budget()
            .agent_loop()
            .map_err(|_| PublicRunError::Integrity)?,
        manifest
            .budget()
            .model_calls()
            .map_err(|_| PublicRunError::Integrity)?,
    );
    let tick = runtime
        .tick(
            store,
            &mut HostEventFactory,
            lease,
            &CapabilityRegistry::new(),
            &RejectResolver,
            &mut UnusedPlanner,
            &mut RejectMaterializer,
        )
        .map_err(|_| PublicRunError::Integrity)?;
    if !matches!(tick, AgentLoopTick::ModelCallRecoveryRequired { .. }) {
        return Err(PublicRunError::Integrity);
    }
    Ok(())
}

struct RejectResolver;

impl ResourceResolver for RejectResolver {
    fn resolve(&self, _scope: &str, _resource: &str) -> Result<String, ResourceResolutionFailure> {
        Err(ResourceResolutionFailure::OutsideHostBoundary)
    }
}

struct UnusedPlanner;

impl PlannerPort for UnusedPlanner {
    fn planner_id(&self) -> &'static str {
        "xgeny.cli.unused-recovery"
    }

    fn request_profile_digest(&self) -> &'static str {
        "sha256:0000000000000000000000000000000000000000000000000000000000000000"
    }

    fn plan(
        &mut self,
        _request: &PlannerCallRequest<'_>,
    ) -> Result<PlanProposal, PlannerPortFailure> {
        Err(PlannerPortFailure::Unavailable)
    }
}

struct RejectMaterializer;

impl PlanMaterializer for RejectMaterializer {
    fn materialize(
        &mut self,
        _request: PlanMaterializationRequest<'_>,
    ) -> Result<ReconstructableMaterialReference, PlanMaterializerFailure> {
        Err(PlanMaterializerFailure::Rejected)
    }
}

fn response_contract(
    config: OpenAiPlannerConfig,
    conversation_responses: bool,
) -> Result<OpenAiPlannerConfig, PublicRunError> {
    if conversation_responses {
        config
            .with_conversation_responses()
            .map_err(map_provider_config)
    } else {
        Ok(config)
    }
}

fn final_response_contract(
    config: OpenAiPlannerConfig,
    schema: Option<&serde_json::Value>,
    checks: Option<&[xgen_provider_openai::CompletionCheck]>,
) -> Result<OpenAiPlannerConfig, PublicRunError> {
    let config = if let Some(schema) = schema {
        config
            .with_completion_schema(
                &serde_jcs::to_string(schema).map_err(|_| PublicRunError::Configuration)?,
            )
            .map_err(map_provider_config)?
    } else {
        config
    };
    if let Some(checks) = checks {
        config
            .with_completion_checks(checks)
            .map_err(map_provider_config)
    } else {
        Ok(config)
    }
}

fn validate_completion_catalog(
    checks: Option<&[xgen_provider_openai::CompletionCheck]>,
    process: Option<&ProcessTooling>,
    scope: Option<&[String]>,
) -> Result<(), PublicRunError> {
    if let Some(checks) = checks {
        if scope.is_some_and(|ids| !ids.iter().any(|id| id == PROCESS_EXECUTE_CAPABILITY_ID)) {
            return Err(PublicRunError::Configuration);
        }
        let process = process.ok_or(PublicRunError::Configuration)?;
        for check in checks {
            let executable = check.argv.first().ok_or(PublicRunError::Configuration)?;
            let resource = process
                .workspace()
                .resolver()
                .resolve(PROCESS_EXECUTE_SCOPE, executable)
                .map_err(|_| PublicRunError::Configuration)?;
            if !process.authorization().authorizes_resource(&resource) {
                return Err(PublicRunError::Configuration);
            }
        }
    }
    Ok(())
}

fn planner_config(
    base_url: &str,
    planner_id: &str,
    model: &str,
    tokenizer: &str,
    limits: InferenceLimits,
    options: RequestOptions,
    planning_constraints_required: bool,
) -> Result<OpenAiPlannerConfig, PublicRunError> {
    let endpoint = crate::agy::endpoint(base_url).map_err(|()| PublicRunError::Configuration)?;
    if crate::agy::is_agy(base_url) {
        crate::agy::Spec::parse(base_url)
            .and_then(|spec| spec.verify())
            .map_err(|()| PublicRunError::ConfigurationMismatch {
                field: "agy_executable_or_policy",
                changed_items: Vec::new(),
            })?;
        if options.response_format != xgen_provider_openai::ResponseFormat::JsonObject
            || options.thinking != xgen_provider_openai::ThinkingMode::Default
            || options.parameter_style != xgen_provider_openai::ParameterStyle::Compatible
        {
            return Err(PublicRunError::Configuration);
        }
    }
    let config = OpenAiPlannerConfig::new(&endpoint, planner_id, model, tokenizer)
        .and_then(|config| config.with_max_output_tokens(limits.max_output_tokens()))
        .and_then(|config| config.with_timeout(limits.timeout()))
        .and_then(|config| config.with_response_format(options.response_format))
        .and_then(|config| config.with_thinking(options.thinking))
        .and_then(|config| config.with_parameter_style(options.parameter_style))
        .and_then(artifact_schema_from_environment)
        .map_err(map_provider_config)?;
    if planning_constraints_required {
        config
            .with_planning_constraints_required()
            .map_err(map_provider_config)
    } else {
        Ok(config)
    }
}

// Per-invocation host contract, not a model-profile default. Resume checks the
// resulting schema-bound request digest before sending anything.
fn artifact_schema_from_environment(
    config: OpenAiPlannerConfig,
) -> Result<OpenAiPlannerConfig, OpenAiPlannerConfigError> {
    match crate::compatible_environment("XGEN_OPENAI_ARTIFACT_SCHEMA") {
        Some(encoded) => {
            let encoded = encoded
                .into_string()
                .map_err(|_| OpenAiPlannerConfigError::InvalidProfileField("artifact_schema"))?;
            config.with_artifact_schema(&encoded)
        }
        None => Ok(config),
    }
}

fn remote_planner(
    config: OpenAiPlannerConfig,
    credential: Option<BearerCredential>,
    base_url: &str,
    limits: InferenceLimits,
) -> Result<OpenAiPlanner, PublicRunError> {
    if crate::agy::is_agy(base_url) {
        if credential.is_some() {
            return Err(PublicRunError::Configuration);
        }
        let spec = crate::agy::Spec::parse(base_url).map_err(|()| PublicRunError::Configuration)?;
        let mut transport = crate::agy::Transport::new(spec, config.model(), limits.timeout())
            .map_err(|()| PublicRunError::Configuration)?;
        return Ok(
            OpenAiPlanner::with_external_transport(config, move |body, limit| {
                transport.send(body, limit)
            })
            .with_prompt_byte_limit(crate::agy::prompt_limit()),
        );
    }
    let planner = OpenAiPlanner::new(config, credential).map_err(map_provider_config)?;
    Ok(match http_prompt_byte_limit()? {
        Some(limit) => planner.with_prompt_byte_limit(limit),
        None => planner,
    })
}

/// Smallest and largest whole-prompt limit `XGEN_OPENAI_MAX_PROMPT_BYTES` accepts.
const MIN_PROMPT_BYTE_LIMIT: usize = 16 * 1024;
const MAX_PROMPT_BYTE_LIMIT: usize = 1024 * 1024;

/// Optional whole-prompt limit for an HTTP model whose context window is smaller than the Run's
/// context budget, such as a local model served with a short context (ADR-0097). It only bounds
/// the planning context the runtime builds; requests under it are unchanged.
fn http_prompt_byte_limit() -> Result<Option<usize>, PublicRunError> {
    let Some(raw) = std::env::var_os("XGEN_OPENAI_MAX_PROMPT_BYTES") else {
        return Ok(None);
    };
    raw.to_str()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| (MIN_PROMPT_BYTE_LIMIT..=MAX_PROMPT_BYTE_LIMIT).contains(value))
        .map(Some)
        .ok_or(PublicRunError::Configuration)
}

fn map_provider_config(_error: OpenAiPlannerConfigError) -> PublicRunError {
    PublicRunError::Configuration
}

fn map_model_check_failure(error: OpenAiModelCheckFailure) -> ModelCheckError {
    match error {
        OpenAiModelCheckFailure::AuthenticationRejected => ModelCheckError::AuthenticationRejected,
        OpenAiModelCheckFailure::RateLimited => ModelCheckError::RateLimited,
        OpenAiModelCheckFailure::Timeout => ModelCheckError::Timeout,
        OpenAiModelCheckFailure::RequestRejected => ModelCheckError::RequestRejected,
        OpenAiModelCheckFailure::Unavailable => ModelCheckError::Unavailable,
        OpenAiModelCheckFailure::InvalidResponse => ModelCheckError::InvalidResponse,
        OpenAiModelCheckFailure::ModelNotAdvertised => ModelCheckError::ModelNotAdvertised,
    }
}

fn map_compatibility_check_failure(error: OpenAiCompatibilityCheckFailure) -> ModelCheckError {
    match error {
        OpenAiCompatibilityCheckFailure::Timeout => ModelCheckError::Timeout,
        OpenAiCompatibilityCheckFailure::Unavailable => ModelCheckError::Unavailable,
        OpenAiCompatibilityCheckFailure::InvalidResponse => ModelCheckError::IncompatibleResponse,
        OpenAiCompatibilityCheckFailure::ProviderLimit => ModelCheckError::RateLimited,
        OpenAiCompatibilityCheckFailure::OutputTruncated => ModelCheckError::OutputTruncated,
        OpenAiCompatibilityCheckFailure::RequestRejected => ModelCheckError::RequestRejected,
    }
}

fn map_model_check_config(error: OpenAiPlannerConfigError) -> ModelCheckError {
    match error {
        OpenAiPlannerConfigError::InvalidBaseUrl => ModelCheckError::InvalidBaseUrl,
        OpenAiPlannerConfigError::InvalidBasePath => ModelCheckError::InvalidBasePath,
        OpenAiPlannerConfigError::InvalidProfileField("model") => ModelCheckError::InvalidModel,
        OpenAiPlannerConfigError::InvalidProfileField("tokenizer") => {
            ModelCheckError::InvalidTokenizer
        }
        OpenAiPlannerConfigError::InvalidCredential => ModelCheckError::InvalidCredential,
        OpenAiPlannerConfigError::InsecureCredentialTransport => {
            ModelCheckError::InsecureCredentialTransport
        }
        OpenAiPlannerConfigError::InsecureEndpointTransport => {
            ModelCheckError::InsecureEndpointTransport
        }
        OpenAiPlannerConfigError::InvalidPlannerId
        | OpenAiPlannerConfigError::InvalidProfileField(_)
        | OpenAiPlannerConfigError::InvalidLimit(_)
        | OpenAiPlannerConfigError::ProfileDigest => ModelCheckError::Configuration,
    }
}

fn validate_goal(goal: &str) -> Result<(), PublicRunError> {
    if goal.is_empty()
        || goal.len() > MAX_GOAL_BYTES
        || goal.chars().any(|character| character == '\0')
    {
        return Err(PublicRunError::Configuration);
    }
    Ok(())
}

fn manifest_budget(
    planning_constraints_required: bool,
    max_model_turns: Option<u32>,
) -> Result<ManifestBudget, PublicRunError> {
    match (planning_constraints_required, max_model_turns) {
        (true, Some(turns)) => {
            ManifestBudget::with_model_turns(turns).map_err(|_| PublicRunError::Configuration)
        }
        (true, None) => Ok(ManifestBudget::workspace_discovery()),
        // Single-shot runs have no agent loop to extend; never silently ignore the request.
        (false, Some(_)) => Err(PublicRunError::Configuration),
        (false, None) => Ok(ManifestBudget::default()),
    }
}

fn validate_max_ticks(max_ticks: u32) -> Result<(), PublicRunError> {
    if max_ticks == 0 || max_ticks > MAX_TICKS {
        return Err(PublicRunError::Configuration);
    }
    Ok(())
}

fn acquire_lease(layout: &RunLayout, run_id: &str) -> Result<LocalRunLease, PublicRunError> {
    LocalRunLease::try_acquire(run_id, layout.lease_path()).map_err(|error| match error {
        xgen_runtime::LeaseError::AlreadyHeld => PublicRunError::Busy,
        xgen_runtime::LeaseError::Io => PublicRunError::Internal,
    })
}

pub(crate) fn map_layout_existing(error: crate::run_layout::RunLayoutError) -> PublicRunError {
    match error {
        crate::run_layout::RunLayoutError::Permissions(details) => {
            PublicRunError::StateDirectoryPermissions(details)
        }
        _ => PublicRunError::Configuration,
    }
}

fn map_layout_create(error: crate::run_layout::RunLayoutError) -> PublicRunError {
    match error {
        crate::run_layout::RunLayoutError::Permissions(details) => {
            PublicRunError::StateDirectoryPermissions(details)
        }
        crate::run_layout::RunLayoutError::InvalidRunId => PublicRunError::Configuration,
        crate::run_layout::RunLayoutError::AlreadyExists
        | crate::run_layout::RunLayoutError::Unavailable
        | crate::run_layout::RunLayoutError::InvalidManifest => PublicRunError::Internal,
    }
}

/// Map an un-journaled planner port failure onto the same public classes the journal uses.
///
/// Transport uncertainty stays a recovery boundary; every deterministic rejection carries the
/// durable `ModelCallRejectionReason` class so callers never see a bare `model_rejected`.
fn map_planner_unavailable(run_id: String, failure: PlannerPortFailure) -> LocalCommandResult {
    let reason = match failure {
        PlannerPortFailure::Timeout => {
            return LocalCommandResult::RecoveryRequired {
                run_id,
                reason: RecoveryReason::ModelCallUnknown(ModelCallUnknownReason::Timeout),
            };
        }
        PlannerPortFailure::Unavailable => {
            return LocalCommandResult::RecoveryRequired {
                run_id,
                reason: RecoveryReason::ModelCallUnknown(
                    ModelCallUnknownReason::TransportUnavailable,
                ),
            };
        }
        PlannerPortFailure::InvalidResponse => ModelCallRejectionReason::PlannerInvalidResponse,
        PlannerPortFailure::ProviderLimit => ModelCallRejectionReason::ProviderLimit,
        PlannerPortFailure::RequestTooLarge => ModelCallRejectionReason::RequestTooLarge,
        PlannerPortFailure::RateLimited => ModelCallRejectionReason::RateLimited,
        PlannerPortFailure::OutputTruncated => ModelCallRejectionReason::OutputTruncated,
        PlannerPortFailure::ProviderRejected => ModelCallRejectionReason::ProviderRejected,
    };
    LocalCommandResult::Rejected {
        run_id,
        reason: RejectionReason::ModelRejected(reason),
        provider: None,
    }
}

fn final_output_result(run_id: String, output: &CompletionOutputRecord) -> LocalCommandResult {
    let summary = output.summary().to_owned();
    match output.response_kind() {
        xgen_workgraph::ResponseKind::TaskCompletion => {
            LocalCommandResult::Completed { run_id, summary }
        }
        xgen_workgraph::ResponseKind::Conversation => {
            LocalCommandResult::Responded { run_id, summary }
        }
    }
}

fn map_driver_outcome(
    run_id: &str,
    outcome: DriverOutcome,
) -> Result<LocalCommandResult, PublicRunError> {
    let run_id = run_id.to_owned();
    Ok(match outcome {
        DriverOutcome::CompletionCandidate {
            output: Some(output),
            ..
        } => final_output_result(run_id, &output),
        DriverOutcome::ApprovalPending {
            effect_class: EffectClass::ReadOnly,
            ..
        } => LocalCommandResult::Paused {
            run_id: Some(run_id),
            reason: PauseReason::ReadApprovalRequired,
        },
        DriverOutcome::ApprovalPending {
            effect_class: EffectClass::Idempotent,
            ..
        } => LocalCommandResult::Paused {
            run_id: Some(run_id),
            reason: PauseReason::WriteApprovalRequired,
        },
        DriverOutcome::ApprovalPending {
            effect_class: EffectClass::NonIdempotent,
            ..
        } => LocalCommandResult::Paused {
            run_id: Some(run_id),
            reason: PauseReason::ExecuteApprovalRequired,
        },
        DriverOutcome::CompletionCandidate { output: None, .. }
        | DriverOutcome::ApprovalPending { .. } => {
            return Err(PublicRunError::Integrity);
        }
        DriverOutcome::TickBudgetExhausted => LocalCommandResult::Paused {
            run_id: Some(run_id),
            reason: PauseReason::TickBudgetExhausted,
        },
        DriverOutcome::Quiescent(reason) => match reason {
            AgentLoopQuiescence::FailedSteps => LocalCommandResult::Rejected {
                run_id,
                reason: RejectionReason::FailedWork(None),
                provider: None,
            },
            AgentLoopQuiescence::ManualIntervention => LocalCommandResult::RecoveryRequired {
                run_id,
                reason: RecoveryReason::EffectOutcomeUnknown,
            },
            reason => LocalCommandResult::Paused {
                run_id: Some(run_id),
                reason: PauseReason::Quiescent(reason),
            },
        },
        DriverOutcome::ApprovalDenied { .. } => LocalCommandResult::Rejected {
            run_id,
            reason: RejectionReason::ApprovalDenied,
            provider: None,
        },
        DriverOutcome::AdmissionNotAuthorized { .. } => LocalCommandResult::Rejected {
            run_id,
            reason: RejectionReason::AdmissionRejected,
            provider: None,
        },
        DriverOutcome::ProposalRejected(rejection) => LocalCommandResult::Rejected {
            run_id,
            reason: RejectionReason::ProposalRejected(rejection),
            provider: None,
        },
        DriverOutcome::MaterializerUnavailable(_) => LocalCommandResult::Rejected {
            run_id,
            reason: RejectionReason::MaterialRejected,
            provider: None,
        },
        DriverOutcome::PlannerUnavailable(failure) => map_planner_unavailable(run_id, failure),
        DriverOutcome::ModelCallRecoveryRequired { reason, .. } => {
            LocalCommandResult::RecoveryRequired {
                run_id,
                reason: RecoveryReason::ModelCallUnknown(reason),
            }
        }
        DriverOutcome::ModelCallRejected(reason) => LocalCommandResult::Rejected {
            run_id,
            reason: RejectionReason::ModelRejected(reason),
            provider: None,
        },
        DriverOutcome::ModelEgressRequired => LocalCommandResult::Paused {
            run_id: Some(run_id),
            reason: PauseReason::RemoteModelEgressConsentRequired,
        },
        DriverOutcome::Cancelled => LocalCommandResult::Paused {
            run_id: Some(run_id),
            reason: PauseReason::UserCancelled,
        },
    })
}

struct LocalToolProduct {
    capabilities: CapabilityRegistry,
    adapters: EffectAdapterRegistry,
    verifiers: EffectVerifierRegistry,
    route: ExactLocalRoute,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalExecutionProfileDescriptor<'a> {
    domain: &'static str,
    definition: &'a CapabilityDefinitionBody,
    instance: &'a CapabilityInstanceBody,
    adapter_max_bytes: usize,
    route_profile: &'static str,
    materializer_profile: &'static str,
    material_provider_id: &'static str,
    approval_profile: &'static str,
    host_policy_profile: &'static str,
    user_read_policy_profile: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceDiscoveryProfileDescriptor<'a> {
    domain: &'static str,
    definitions: Vec<&'a CapabilityDefinitionBody>,
    instances: Vec<&'a CapabilityInstanceBody>,
    limits: DiscoveryLimitsDescriptor,
    route_profile: &'static str,
    materializer_profile: &'static str,
    material_provider_id: &'static str,
    material_catalog_schema_version: i64,
    material_recipe_domain: &'static str,
    material_recipe_format_version: u32,
    material_recipe_max_bytes: usize,
    planning_constraint_profile: &'static str,
    approval_profile: &'static str,
    host_policy_profile: &'static str,
    user_read_policy_profile: &'static str,
    user_write_policy_profile: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveryLimitsDescriptor {
    read_text_bytes: usize,
    write_atomic_bytes: usize,
    apply_patch_bytes: usize,
    apply_patch_edits: usize,
    list_entries: usize,
    directory_scan_entries: usize,
    search_query_bytes: usize,
    search_query_unicode_scalars: usize,
    search_matches: usize,
    search_visited_entries: usize,
    search_file_bytes: usize,
    search_total_bytes: usize,
    search_preview_bytes: usize,
    read_text_lines_count: u64,
    read_text_lines_file_bytes: usize,
    read_text_lines_content_bytes: usize,
    query_output_canonical_bytes: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProcessExecutionProfileDescriptor<'a> {
    domain: &'static str,
    filesystem_profile_digest: &'a str,
    definition: &'a CapabilityDefinitionBody,
    instance: &'a CapabilityInstanceBody,
    executable_authorization_digest: &'a str,
    executable_catalog_profile: &'static str,
    environment_profile: &'static str,
    minimum_capture_bytes: usize,
    maximum_capture_bytes: usize,
    maximum_timeout_ms: u64,
    route_profile: &'static str,
    materializer_profile: &'static str,
    material_provider_id: &'static str,
    material_catalog_schema_version: i64,
    material_recipe_domain: &'static str,
    material_recipe_format_version: u32,
    material_recipe_max_bytes: usize,
    planning_constraint_profile: &'static str,
    approval_profile: &'static str,
    host_policy_profile: &'static str,
    user_execute_policy_profile: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_search: Option<WebSearchExecutionProfileDescriptor>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    terminals: Vec<TerminalExecutionProfileDescriptor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WebSearchExecutionProfileDescriptor {
    definition: CapabilityDefinitionBody,
    instance: CapabilityInstanceBody,
    host_policy_profile: &'static str,
    material_recipe_domain: &'static str,
    material_recipe_format_version: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TerminalExecutionProfileDescriptor {
    definition: CapabilityDefinitionBody,
    instance: CapabilityInstanceBody,
    host_policy_profile: &'static str,
    material_recipe_domain: &'static str,
    material_recipe_format_version: u32,
}

fn bind_manifest_options(
    manifest: RunManifest,
    process: Option<&ProcessTooling>,
    conversation_responses: bool,
) -> Result<RunManifest, PublicRunError> {
    let manifest = match process {
        Some(process) => manifest
            .with_process_fingerprints(process.workspace().diagnostic_fingerprints())
            .map_err(|_| PublicRunError::Configuration)?,
        None => manifest,
    };
    if conversation_responses {
        manifest
            .with_conversation_responses()
            .map_err(|_| PublicRunError::Configuration)
    } else {
        Ok(manifest)
    }
}

fn local_execution_profile_digest(
    workspace: &WorkspaceRoot,
    catalog: &LocalReadCatalog,
    process: Option<&ProcessTooling>,
) -> Result<String, PublicRunError> {
    let filesystem_profile_digest = filesystem_execution_profile_digest(workspace, catalog)?;
    let Some(process) = process else {
        return Ok(filesystem_profile_digest);
    };
    let (definition, instance) = process_spec(process.workspace())?;
    let canonical = serde_jcs::to_vec(&ProcessExecutionProfileDescriptor {
        domain: PROCESS_EXECUTION_PROFILE_DOMAIN,
        filesystem_profile_digest: &filesystem_profile_digest,
        definition: &definition,
        instance: &instance,
        executable_authorization_digest: process.authorization().catalog_digest(),
        executable_catalog_profile: PROCESS_EXECUTABLE_CATALOG_PROFILE,
        environment_profile: SAFE_PROCESS_ENVIRONMENT_PROFILE,
        minimum_capture_bytes: MIN_CAPTURE_BYTES,
        maximum_capture_bytes: MAX_CAPTURE_BYTES,
        maximum_timeout_ms: MAX_PROCESS_TIMEOUT_MS,
        route_profile: PROCESS_ROUTE_PROFILE,
        materializer_profile: PROCESS_MATERIALIZER_PROFILE,
        material_provider_id: PROCESS_MATERIAL_PROVIDER_ID,
        material_catalog_schema_version: WORKSPACE_READ_MATERIAL_CATALOG_SCHEMA_VERSION,
        material_recipe_domain: PROCESS_RECIPE_DOMAIN,
        material_recipe_format_version: PROCESS_RECIPE_FORMAT_VERSION,
        material_recipe_max_bytes: MAX_RECIPE_BYTES,
        planning_constraint_profile: PROCESS_PLANNING_CONSTRAINT_PROFILE,
        approval_profile: PROCESS_APPROVAL_PROFILE,
        host_policy_profile: PROCESS_HOST_POLICY_PROFILE,
        user_execute_policy_profile: USER_EXECUTE_POLICY_PROFILE,
        terminals: terminal_specs(process.workspace())?
            .into_iter()
            .map(
                |(definition, instance)| TerminalExecutionProfileDescriptor {
                    definition,
                    instance,
                    host_policy_profile: TERMINAL_HOST_POLICY_PROFILE,
                    material_recipe_domain: TERMINAL_RECIPE_DOMAIN,
                    material_recipe_format_version: TERMINAL_RECIPE_FORMAT_VERSION,
                },
            )
            .collect(),
        web_search: web_search_spec(process.workspace())?.map(|(definition, instance)| {
            WebSearchExecutionProfileDescriptor {
                definition,
                instance,
                host_policy_profile: WEB_SEARCH_HOST_POLICY_PROFILE,
                material_recipe_domain: WEB_SEARCH_RECIPE_DOMAIN,
                material_recipe_format_version: WEB_SEARCH_RECIPE_FORMAT_VERSION,
            }
        }),
    })
    .map_err(|_| PublicRunError::Internal)?;
    Ok(sha256_digest(&canonical))
}

fn filesystem_execution_profile_digest(
    workspace: &WorkspaceRoot,
    catalog: &LocalReadCatalog,
) -> Result<String, PublicRunError> {
    if catalog.workspace_authorization().is_some() {
        return workspace_discovery_profile_digest(workspace);
    }
    let (definition, instance) = read_text_spec(workspace)?;
    let canonical = serde_jcs::to_vec(&LocalExecutionProfileDescriptor {
        domain: LOCAL_EXECUTION_PROFILE_DOMAIN,
        definition: &definition,
        instance: &instance,
        adapter_max_bytes: ReadTextLimits::default().max_bytes(),
        route_profile: ROUTE_PROFILE,
        materializer_profile: MATERIALIZER_PROFILE,
        material_provider_id: ALLOW_FILE_PROVIDER_ID,
        approval_profile: APPROVAL_PROFILE,
        host_policy_profile: HOST_POLICY_PROFILE,
        user_read_policy_profile: USER_READ_POLICY_PROFILE,
    })
    .map_err(|_| PublicRunError::Internal)?;
    Ok(sha256_digest(&canonical))
}

fn workspace_discovery_profile_digest(workspace: &WorkspaceRoot) -> Result<String, PublicRunError> {
    let specs = workspace_discovery_specs(workspace)?;
    let canonical = serde_jcs::to_vec(&WorkspaceDiscoveryProfileDescriptor {
        domain: WORKSPACE_DISCOVERY_PROFILE_DOMAIN,
        definitions: specs.iter().map(|(definition, _)| definition).collect(),
        instances: specs.iter().map(|(_, instance)| instance).collect(),
        limits: DiscoveryLimitsDescriptor {
            read_text_bytes: ReadTextLimits::default().max_bytes(),
            write_atomic_bytes: MAX_WRITE_ATOMIC_BYTES,
            apply_patch_bytes: MAX_APPLY_PATCH_BYTES,
            apply_patch_edits: MAX_APPLY_PATCH_EDITS,
            list_entries: MAX_LIST_DIRECTORY_ENTRIES,
            directory_scan_entries: MAX_DIRECTORY_SCAN_ENTRIES,
            search_query_bytes: MAX_SEARCH_QUERY_BYTES,
            search_query_unicode_scalars: MAX_SEARCH_QUERY_UNICODE_SCALARS,
            search_matches: MAX_SEARCH_MATCHES,
            search_visited_entries: MAX_SEARCH_VISITED_ENTRIES,
            search_file_bytes: MAX_SEARCH_FILE_BYTES,
            search_total_bytes: MAX_SEARCH_TOTAL_BYTES,
            search_preview_bytes: MAX_SEARCH_PREVIEW_BYTES,
            read_text_lines_count: MAX_READ_TEXT_LINES_COUNT,
            read_text_lines_file_bytes: MAX_READ_TEXT_LINES_FILE_BYTES,
            read_text_lines_content_bytes: MAX_READ_TEXT_LINES_CONTENT_BYTES,
            query_output_canonical_bytes: MAX_QUERY_OUTPUT_CANONICAL_BYTES,
        },
        route_profile: WORKSPACE_ROUTE_PROFILE,
        materializer_profile: WORKSPACE_MATERIALIZER_PROFILE,
        material_provider_id: WORKSPACE_READ_MATERIAL_PROVIDER_ID,
        material_catalog_schema_version: WORKSPACE_READ_MATERIAL_CATALOG_SCHEMA_VERSION,
        material_recipe_domain: WORKSPACE_READ_RECIPE_DOMAIN,
        material_recipe_format_version: WORKSPACE_READ_RECIPE_FORMAT_VERSION,
        material_recipe_max_bytes: MAX_RECIPE_BYTES,
        planning_constraint_profile: WORKSPACE_PLANNING_CONSTRAINT_PROFILE,
        approval_profile: WORKSPACE_APPROVAL_PROFILE,
        host_policy_profile: WORKSPACE_HOST_POLICY_PROFILE,
        user_read_policy_profile: USER_READ_POLICY_PROFILE,
        user_write_policy_profile: USER_WRITE_POLICY_PROFILE,
    })
    .map_err(|_| PublicRunError::Internal)?;
    Ok(sha256_digest(&canonical))
}

fn read_text_spec(
    workspace: &WorkspaceRoot,
) -> Result<(CapabilityDefinitionBody, CapabilityInstanceBody), PublicRunError> {
    filesystem_spec(
        include_str!(
            "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-read-text.json"
        ),
        READ_TEXT_CAPABILITY_ID,
        READ_TEXT_CONTRACT_VERSION,
        "local.fs.builtin.v1",
        workspace.binding(),
    )
}

fn process_spec(
    workspace: &xgen_adapter_process::ProcessWorkspace,
) -> Result<(CapabilityDefinitionBody, CapabilityInstanceBody), PublicRunError> {
    filesystem_spec(
        include_str!(
            "../../../protocol/fixtures/v1alpha1/valid/capability-definition.process-execute.json"
        ),
        PROCESS_EXECUTE_CAPABILITY_ID,
        PROCESS_EXECUTE_CONTRACT_VERSION,
        "local.process.execute.builtin.v1",
        workspace.binding(),
    )
}

fn web_search_spec(
    workspace: &xgen_adapter_process::ProcessWorkspace,
) -> Result<Option<(CapabilityDefinitionBody, CapabilityInstanceBody)>, PublicRunError> {
    let Some(adapter) = workspace.web_search_adapter() else {
        return Ok(None);
    };
    let (definition, mut instance) = filesystem_spec(
        include_str!(
            "../../../protocol/fixtures/v1alpha1/valid/capability-definition.web-search.json"
        ),
        WEB_SEARCH_CAPABILITY_ID,
        WEB_SEARCH_CONTRACT_VERSION,
        "local.web.search.builtin.v1",
        adapter.binding(),
    )?;
    instance.data_boundary = DataBoundary::External;
    instance.hints = None;
    Ok(Some((definition, instance)))
}

fn terminal_specs(
    workspace: &xgen_adapter_process::ProcessWorkspace,
) -> Result<Vec<(CapabilityDefinitionBody, CapabilityInstanceBody)>, PublicRunError> {
    let fixtures = [
        include_str!(
            "../../../protocol/fixtures/v1alpha1/valid/capability-definition.terminal-start.json"
        ),
        include_str!(
            "../../../protocol/fixtures/v1alpha1/valid/capability-definition.terminal-read.json"
        ),
        include_str!(
            "../../../protocol/fixtures/v1alpha1/valid/capability-definition.terminal-write.json"
        ),
        include_str!(
            "../../../protocol/fixtures/v1alpha1/valid/capability-definition.terminal-terminate.json"
        ),
    ];
    workspace
        .terminal_adapters()
        .into_iter()
        .zip(fixtures)
        .map(|(adapter, fixture)| {
            filesystem_spec(
                fixture,
                adapter.operation().capability_id(),
                TERMINAL_VERSION,
                &format!("local.terminal.{:?}.builtin.v1", adapter.operation()).to_lowercase(),
                adapter.binding(),
            )
        })
        .collect()
}

fn filesystem_spec(
    definition_json: &str,
    capability_id: &str,
    contract_version: &str,
    instance_id: &str,
    binding: xgen_domain::InstanceBinding,
) -> Result<(CapabilityDefinitionBody, CapabilityInstanceBody), PublicRunError> {
    let document: ProtocolDocument =
        serde_json::from_str(definition_json).map_err(|_| PublicRunError::Internal)?;
    let ProtocolDocument::CapabilityDefinition(definition) = document else {
        return Err(PublicRunError::Internal);
    };
    let definition: CapabilityDefinitionBody = *definition;
    if definition.metadata.id != capability_id
        || definition.metadata.contract_version != contract_version
    {
        return Err(PublicRunError::Internal);
    }
    let document: ProtocolDocument = serde_json::from_str(include_str!(
        "../../../protocol/fixtures/v1alpha1/valid/capability-instance.local-fs.json"
    ))
    .map_err(|_| PublicRunError::Internal)?;
    let ProtocolDocument::CapabilityInstance(instance) = document else {
        return Err(PublicRunError::Internal);
    };
    let mut instance: CapabilityInstanceBody = *instance;
    instance_id.clone_into(&mut instance.instance_id);
    instance.definition = CapabilityRef {
        capability_id: definition.metadata.id.clone(),
        contract_version: definition.metadata.contract_version.clone(),
    };
    instance.platform = Platform {
        os: host_os()?,
        arch: host_arch()?,
    };
    instance.binding = binding;
    instance.features.cancellable = false;
    Ok((definition, instance))
}

fn workspace_discovery_specs(
    workspace: &WorkspaceRoot,
) -> Result<Vec<(CapabilityDefinitionBody, CapabilityInstanceBody)>, PublicRunError> {
    Ok(vec![
        filesystem_spec(
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-apply-patch.json"
            ),
            APPLY_PATCH_CAPABILITY_ID,
            APPLY_PATCH_CONTRACT_VERSION,
            "local.fs.apply-patch.builtin.v1",
            workspace.apply_patch_binding(),
        )?,
        filesystem_spec(
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-list-directory.json"
            ),
            LIST_DIRECTORY_CAPABILITY_ID,
            LIST_DIRECTORY_CONTRACT_VERSION,
            "local.fs.list-directory.builtin.v1",
            workspace.list_directory_binding(),
        )?,
        read_text_spec(workspace)?,
        filesystem_spec(
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-read-text-lines.json"
            ),
            READ_TEXT_LINES_CAPABILITY_ID,
            READ_TEXT_LINES_CONTRACT_VERSION,
            "local.fs.read-text-lines.builtin.v1",
            workspace.read_text_lines_binding(),
        )?,
        filesystem_spec(
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-search-text.json"
            ),
            SEARCH_TEXT_CAPABILITY_ID,
            SEARCH_TEXT_CONTRACT_VERSION,
            "local.fs.search-text.builtin.v1",
            workspace.search_text_binding(),
        )?,
        filesystem_spec(
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-stat.json"
            ),
            STAT_CAPABILITY_ID,
            STAT_CONTRACT_VERSION,
            "local.fs.stat.builtin.v1",
            workspace.stat_binding(),
        )?,
        filesystem_spec(
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-write-atomic.json"
            ),
            WRITE_ATOMIC_CAPABILITY_ID,
            WRITE_ATOMIC_CONTRACT_VERSION,
            "local.fs.write-atomic.builtin.v1",
            workspace.write_atomic_binding(),
        )?,
    ])
}

fn local_tool_product(
    workspace: &WorkspaceRoot,
    catalog: &LocalReadCatalog,
    process: Option<&ProcessTooling>,
) -> Result<LocalToolProduct, PublicRunError> {
    let workspace_discovery = catalog.workspace_discovery();
    let mut specs = if workspace_discovery {
        workspace_discovery_specs(workspace)?
    } else {
        vec![read_text_spec(workspace)?]
    };
    if let Some(process) = process {
        specs.push(process_spec(process.workspace())?);
        specs.extend(terminal_specs(process.workspace())?);
        if let Some(spec) = web_search_spec(process.workspace())? {
            specs.push(spec);
        }
    }
    let mut capabilities = CapabilityRegistry::new();
    let mut routes = Vec::with_capacity(specs.len());
    for (definition, instance) in specs {
        routes.push((instance.definition.clone(), instance.instance_id.clone()));
        capabilities
            .register_schema_validated_definition(definition)
            .map_err(|_| PublicRunError::Internal)?;
        capabilities
            .register_schema_validated_instance(instance)
            .map_err(|_| PublicRunError::Internal)?;
    }
    let mut adapters = EffectAdapterRegistry::new();
    let read_adapter = workspace.read_text_adapter(ReadTextLimits::default());
    let read_verifier = read_adapter.verifier();
    adapters
        .register(&workspace.binding(), read_adapter)
        .map_err(|_| PublicRunError::Internal)?;
    let mut verifiers = EffectVerifierRegistry::new();
    verifiers
        .register(&workspace.binding(), read_verifier)
        .map_err(|_| PublicRunError::Internal)?;
    if workspace_discovery {
        for (binding, query_adapter) in [
            (
                workspace.list_directory_binding(),
                workspace.list_directory_adapter(),
            ),
            (
                workspace.read_text_lines_binding(),
                workspace.read_text_lines_adapter(),
            ),
            (
                workspace.search_text_binding(),
                workspace.search_text_adapter(),
            ),
            (workspace.stat_binding(), workspace.stat_adapter()),
        ] {
            let query_verifier = query_adapter.verifier();
            adapters
                .register(&binding, query_adapter)
                .map_err(|_| PublicRunError::Internal)?;
            verifiers
                .register(&binding, query_verifier)
                .map_err(|_| PublicRunError::Internal)?;
        }

        let write_adapter = workspace.write_atomic_adapter();
        let write_verifier = write_adapter.verifier();
        adapters
            .register(&workspace.write_atomic_binding(), write_adapter)
            .map_err(|_| PublicRunError::Internal)?;
        verifiers
            .register(&workspace.write_atomic_binding(), write_verifier)
            .map_err(|_| PublicRunError::Internal)?;

        let patch_adapter = workspace.apply_patch_adapter();
        let patch_verifier = patch_adapter.verifier();
        adapters
            .register(&workspace.apply_patch_binding(), patch_adapter)
            .map_err(|_| PublicRunError::Internal)?;
        verifiers
            .register(&workspace.apply_patch_binding(), patch_verifier)
            .map_err(|_| PublicRunError::Internal)?;
    }
    if let Some(process) = process {
        let process_adapter = process.workspace().adapter();
        let process_verifier = process_adapter.verifier();
        adapters
            .register(&process.workspace().binding(), process_adapter)
            .map_err(|_| PublicRunError::Internal)?;
        verifiers
            .register(&process.workspace().binding(), process_verifier)
            .map_err(|_| PublicRunError::Internal)?;
        register_web_search(process.workspace(), &mut adapters, &mut verifiers)?;
        register_terminals(process.workspace(), &mut adapters, &mut verifiers)?;
    }
    Ok(LocalToolProduct {
        capabilities,
        adapters,
        verifiers,
        route: ExactLocalRoute { routes },
    })
}

fn discovery_specs(
    discovery: &DiscoveryCatalog,
) -> Result<Vec<(CapabilityDefinitionBody, CapabilityInstanceBody)>, PublicRunError> {
    if discovery.is_empty() {
        return Ok(Vec::new());
    }
    let mut fixtures = vec![
        (
            graph_discovery::SEARCH,
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.tools-search.json"
            ),
        ),
        (
            graph_discovery::DESCRIBE,
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.tools-describe.json"
            ),
        ),
    ];
    if discovery.has_connections() {
        fixtures.push((
            crate::http_read::READ,
            include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.http-read.json"
            ),
        ));
    }
    fixtures
        .into_iter()
        .map(|(operation, fixture)| {
            let (definition, mut instance) = filesystem_spec(
                fixture,
                operation,
                graph_discovery::version(operation),
                &format!(
                    "local.tools.{}.builtin.v1",
                    operation
                        .rsplit('/')
                        .next()
                        .ok_or(PublicRunError::Internal)?
                ),
                discovery.adapter(operation).binding(),
            )?;
            instance.hints = None;
            if operation == crate::http_read::READ {
                instance.data_boundary = DataBoundary::External;
            }
            Ok((definition, instance))
        })
        .collect()
}

fn register_discovery(
    discovery: &DiscoveryCatalog,
    capabilities: &mut CapabilityRegistry,
    adapters: &mut EffectAdapterRegistry,
    verifiers: &mut EffectVerifierRegistry,
    route: &mut ExactLocalRoute,
) -> Result<(), PublicRunError> {
    for (definition, instance) in discovery_specs(discovery)? {
        let operation = match definition.metadata.id.as_str() {
            graph_discovery::SEARCH => graph_discovery::SEARCH,
            graph_discovery::DESCRIBE => graph_discovery::DESCRIBE,
            crate::http_read::READ => crate::http_read::READ,
            _ => return Err(PublicRunError::Internal),
        };
        let adapter = discovery.adapter(operation);
        let binding = adapter.binding();
        let verifier = adapter.verifier();
        route
            .routes
            .push((instance.definition.clone(), instance.instance_id.clone()));
        capabilities
            .register_schema_validated_definition(definition)
            .map_err(|_| PublicRunError::Internal)?;
        capabilities
            .register_schema_validated_instance(instance)
            .map_err(|_| PublicRunError::Internal)?;
        adapters
            .register(&binding, adapter)
            .map_err(|_| PublicRunError::Internal)?;
        verifiers
            .register(&binding, verifier)
            .map_err(|_| PublicRunError::Internal)?;
    }
    Ok(())
}

fn execution_profile_with_discovery(
    workspace: &WorkspaceRoot,
    catalog: &LocalReadCatalog,
    process: Option<&ProcessTooling>,
    snapshots: &graph_discovery::Snapshots,
    connections: &crate::http_read::Connections,
    overrides: &crate::http_read::BearerOverrides,
    scope: Option<&[String]>,
) -> Result<String, PublicRunError> {
    let local_digest = local_execution_profile_digest(workspace, catalog, process)?;

    let discovery = DiscoveryCatalog::saved(snapshots.clone())
        .and_then(|catalog| catalog.with_connections(connections.clone()))
        .and_then(|catalog| catalog.with_bearer_overrides(overrides.clone()))
        .map_err(|()| PublicRunError::Configuration)?;
    if scope.is_some() {
        let product = local_tool_product(workspace, catalog, process)?;
        let specs = discovery_specs(&discovery)?;
        crate::capability_scope::validate_available(
            scope,
            product
                .capabilities
                .definitions()
                .map(|d| d.metadata.id.as_str())
                .chain(specs.iter().map(|(d, _)| d.metadata.id.as_str())),
        )
        .map_err(|()| PublicRunError::Configuration)?;
    }
    if snapshots.is_empty() {
        return bind_capability_scope_digest(local_digest, scope);
    }
    let mut profile = serde_json::json!({
        "domain":"xgen.cli.local-and-tool-discovery-execution-profile/v1",
        "local_profile_digest":local_digest,
        "discovery_specs":discovery_specs(&discovery)?,
        "backend":"graph-tool-call", "backend_version":"0.47.0", "offline":true,
        "max_output_bytes":graph_discovery::MAX_OUTPUT,
        "material_provider":graph_discovery::PROVIDER,
        "material_recipe_domain":"xgen.cli.tool-discovery-recipe/v1",
        "host_policy_profile":"xgen.cli.host-tool-discovery/v1",
        "http_read_profile": if connections.is_empty() { serde_json::Value::Null } else { serde_json::json!({"profile":crate::http_read::PROFILE,"host_selected_post":true,"max_body_bytes":32768,"timeout_seconds":30,"redirects":false,"proxy":false}) },
    });
    if connections.is_empty() {
        profile
            .as_object_mut()
            .ok_or(PublicRunError::Internal)?
            .remove("http_read_profile");
    }
    bind_capability_scope_digest(
        sha256_digest(&serde_jcs::to_vec(&profile).map_err(|_| PublicRunError::Internal)?),
        scope,
    )
}

fn bind_capability_scope_digest(
    base: String,
    scope: Option<&[String]>,
) -> Result<String, PublicRunError> {
    let Some(scope) = scope else { return Ok(base) };
    let profile = serde_json::json!({"domain":"xgen.cli.capability-scope/v1","base":base,"capabilities":scope});
    Ok(sha256_digest(
        &serde_jcs::to_vec(&profile).map_err(|_| PublicRunError::Internal)?,
    ))
}

fn register_web_search(
    workspace: &xgen_adapter_process::ProcessWorkspace,
    adapters: &mut EffectAdapterRegistry,
    verifiers: &mut EffectVerifierRegistry,
) -> Result<(), PublicRunError> {
    if let Some(search_adapter) = workspace.web_search_adapter() {
        let binding = search_adapter.binding();
        let search_verifier = search_adapter.verifier();
        adapters
            .register(&binding, search_adapter)
            .map_err(|_| PublicRunError::Internal)?;
        verifiers
            .register(&binding, search_verifier)
            .map_err(|_| PublicRunError::Internal)?;
    }
    Ok(())
}

fn register_terminals(
    workspace: &xgen_adapter_process::ProcessWorkspace,
    adapters: &mut EffectAdapterRegistry,
    verifiers: &mut EffectVerifierRegistry,
) -> Result<(), PublicRunError> {
    for adapter in workspace.terminal_adapters() {
        let binding = adapter.binding();
        let verifier = adapter.verifier();
        adapters
            .register(&binding, adapter)
            .map_err(|_| PublicRunError::Internal)?;
        verifiers
            .register(&binding, verifier)
            .map_err(|_| PublicRunError::Internal)?;
    }
    Ok(())
}

struct LocalResourceResolver {
    discovery: DiscoveryCatalog,
    filesystem: WorkspaceResourceResolver,
    process: Option<ProcessResourceResolver>,
    web_search_enabled: bool,
}

impl ResourceResolver for LocalResourceResolver {
    fn resolve(&self, scope: &str, resource: &str) -> Result<String, ResourceResolutionFailure> {
        if scope == crate::http_read::SCOPE {
            return if self.discovery.connection(resource).is_some() {
                graph_discovery::resolve(resource)
            } else {
                Err(ResourceResolutionFailure::InvalidResource)
            };
        }
        if scope == graph_discovery::SCOPE {
            return if self.discovery.contains(resource) {
                graph_discovery::resolve(resource)
            } else {
                Err(ResourceResolutionFailure::InvalidResource)
            };
        }
        if scope == TERMINAL_SCOPE && self.process.is_some() && terminal_supported() {
            return resolve_terminal_session(resource);
        }
        if scope == WEB_SEARCH_SCOPE {
            return if self.web_search_enabled {
                resolve_web_search_query(resource)
            } else {
                Err(ResourceResolutionFailure::UnsupportedScope)
            };
        }
        if scope == PROCESS_EXECUTE_SCOPE {
            return self
                .process
                .as_ref()
                .ok_or(ResourceResolutionFailure::UnsupportedScope)?
                .resolve(scope, resource);
        }
        self.filesystem.resolve(scope, resource)
    }
}

struct ExactLocalRoute {
    routes: Vec<(CapabilityRef, String)>,
}

impl PlannedRoutePort for ExactLocalRoute {
    fn route_for(
        &mut self,
        state: &RunState,
        step_id: &str,
    ) -> Result<RouteRequest, PlannedRouteFailure> {
        let planned = state
            .steps
            .get(step_id)
            .and_then(|step| step.planned_invocation.as_ref())
            .ok_or(PlannedRouteFailure::Rejected)?;
        let once = (planned.capability_id() == WRITE_ATOMIC_CAPABILITY_ID
            && planned.contract_version() == WRITE_ATOMIC_CONTRACT_VERSION)
            || (planned.capability_id() == APPLY_PATCH_CAPABILITY_ID
                && planned.contract_version() == APPLY_PATCH_CONTRACT_VERSION)
            || (planned.capability_id() == PROCESS_EXECUTE_CAPABILITY_ID
                && planned.contract_version() == PROCESS_EXECUTE_CONTRACT_VERSION)
            || (planned.capability_id() == WEB_SEARCH_CAPABILITY_ID
                && planned.contract_version() == WEB_SEARCH_CONTRACT_VERSION)
            || (TerminalOperation::from_capability(planned.capability_id()).is_some()
                && planned.contract_version() == TERMINAL_VERSION);
        if !local_profile_matches_effect_kind(once, planned.execution_profile()) {
            return Err(PlannedRouteFailure::Rejected);
        }
        let (capability, instance_id) = self
            .routes
            .iter()
            .find(|(capability, _)| {
                planned.capability_id() == capability.capability_id
                    && planned.contract_version() == capability.contract_version
            })
            .ok_or(PlannedRouteFailure::Rejected)?;
        Ok(RouteRequest {
            capability: capability.clone(),
            target_platform: Platform {
                os: host_os().map_err(|_| PlannedRouteFailure::Unavailable)?,
                arch: host_arch().map_err(|_| PlannedRouteFailure::Unavailable)?,
            },
            required_features: RequiredRouteFeatures {
                execution_style: xgen_domain::ExecutionStyle::Sync,
                cancellation: false,
                idempotency_key: once,
                idempotency_query: false,
            },
            allowed_trust_levels: vec![TrustLevel::Verified],
            allowed_data_boundaries: vec![if matches!(
                planned.capability_id(),
                WEB_SEARCH_CAPABILITY_ID | crate::http_read::READ
            ) {
                DataBoundary::External
            } else {
                DataBoundary::Local
            }],
            trust_preference: Vec::new(),
            data_boundary_preference: Vec::new(),
            preferred_instance_ids: Vec::new(),
            pinned_instance_id: Some(instance_id.clone()),
        })
    }
}

fn local_profile_matches_effect_kind(once: bool, profile: PlannedExecutionProfile) -> bool {
    matches!(
        (once, profile),
        (
            true,
            PlannedExecutionProfile::LocalSyncOnceV1
                | PlannedExecutionProfile::LocalSyncOnceOccurrenceV1
        ) | (
            false,
            PlannedExecutionProfile::LocalSyncReadOnlyV1
                | PlannedExecutionProfile::LocalSyncReadOnlyOccurrenceV1
        )
    )
}

enum ApprovalCatalog {
    ExactFiles(AllowFileCatalog),
    Workspace(WorkspaceReadAuthorization),
}

impl ApprovalCatalog {
    const fn host_policy_profile(&self) -> &'static str {
        match self {
            Self::ExactFiles(_) => HOST_POLICY_PROFILE,
            Self::Workspace(_) => WORKSPACE_HOST_POLICY_PROFILE,
        }
    }
}

struct ExplicitLocalApproval {
    discovery: DiscoveryCatalog,
    allow_read: bool,
    allow_write: bool,
    allow_execute: bool,
    run_id: String,
    catalog: ApprovalCatalog,
    process: Option<ProcessExecutionAuthorization>,
}

impl ApprovalPort for ExplicitLocalApproval {
    fn decide(
        &mut self,
        request: &ResolvedPermissionRequest,
    ) -> Result<ApprovalDecision, ApprovalPortFailure> {
        let Some((host_policy_profile, user_policy_profile, approved)) =
            self.authorized_action_profiles(request)
        else {
            return Ok(ApprovalDecision::Denied);
        };
        if !approved {
            return Ok(ApprovalDecision::Pending);
        }
        let allowance = || {
            PolicyAllowance::from_trusted_evaluation(
                request.requested_scopes().iter().cloned(),
                request.resources().iter().cloned(),
                request.critical_actions().iter().copied(),
                [GrantLifetime::Once],
            )
        };
        Ok(ApprovalDecision::Approved(Box::new(PolicyInputs::local(
            request,
            PolicyContribution::allow(
                policy_source(
                    PolicySourceKind::Host,
                    "xgeny-cli-host",
                    host_policy_profile,
                ),
                allowance(),
            ),
            PolicyContribution::allow(
                policy_source(
                    PolicySourceKind::UserProfile,
                    "xgeny-cli-user",
                    user_policy_profile,
                ),
                allowance(),
            ),
        ))))
    }
}

impl ExplicitLocalApproval {
    fn authorized_action_profiles(
        &self,
        request: &ResolvedPermissionRequest,
    ) -> Option<(&'static str, &'static str, bool)> {
        if matches!(
            request.capability().capability_id.as_str(),
            graph_discovery::SEARCH | graph_discovery::DESCRIBE | crate::http_read::READ
        ) {
            let scope = if request.capability().capability_id == crate::http_read::READ {
                crate::http_read::SCOPE
            } else {
                graph_discovery::SCOPE
            };
            let exact = request.run_id() == self.run_id
                && request.capability().contract_version
                    == graph_discovery::version(&request.capability().capability_id)
                && request.effect_class() == EffectClass::ReadOnly
                && request.requested_lifetime() == GrantLifetime::Once
                && request.requested_scopes() == [scope]
                && request.resources().len() == 1
                && request.resources().first().is_some_and(|r| {
                    r.scope() == scope
                        && self.discovery.contains(r.canonical_resource())
                        && (scope != crate::http_read::SCOPE
                            || self.discovery.connection(r.canonical_resource()).is_some())
                })
                && request.critical_actions().is_empty();
            return exact.then_some((
                "xgen.cli.host-tool-discovery/v1",
                USER_READ_POLICY_PROFILE,
                self.allow_read,
            ));
        }
        if request.effect_class() == EffectClass::NonIdempotent {
            if TerminalOperation::from_capability(&request.capability().capability_id).is_some() {
                return self.authorized_terminal_profiles(request);
            }
            if request.capability().capability_id == WEB_SEARCH_CAPABILITY_ID {
                return self.authorized_web_search_profiles(request);
            }
            return self.authorized_process_profiles(request);
        }
        let expected_scope = match request.effect_class() {
            EffectClass::ReadOnly => FILESYSTEM_READ_SCOPE,
            EffectClass::Idempotent => FILESYSTEM_WRITE_SCOPE,
            _ => return None,
        };
        let exact = request.run_id() == self.run_id
            && request.requested_lifetime() == GrantLifetime::Once
            && request.requested_scopes().len() == 1
            && request
                .requested_scopes()
                .first()
                .is_some_and(|scope| scope == expected_scope)
            && request.resources().len() == 1
            && request.resources().first().is_some_and(|resource| {
                resource.scope() == expected_scope
                    && match &self.catalog {
                        ApprovalCatalog::ExactFiles(catalog) => {
                            request.effect_class() == EffectClass::ReadOnly
                                && request.capability().capability_id == READ_TEXT_CAPABILITY_ID
                                && request.capability().contract_version
                                    == READ_TEXT_CONTRACT_VERSION
                                && catalog
                                    .contains_canonical_resource(resource.canonical_resource())
                        }
                        ApprovalCatalog::Workspace(authorization) => authorization
                            .authorizes_resource(
                                request.capability(),
                                resource.canonical_resource(),
                            ),
                    }
            })
            && request.critical_actions().is_empty();
        exact.then(|| {
            let (user_profile, approved) = match request.effect_class() {
                EffectClass::ReadOnly => (USER_READ_POLICY_PROFILE, self.allow_read),
                EffectClass::Idempotent => (USER_WRITE_POLICY_PROFILE, self.allow_write),
                _ => unreachable!("effect class was closed above"),
            };
            (self.catalog.host_policy_profile(), user_profile, approved)
        })
    }

    fn authorized_process_profiles(
        &self,
        request: &ResolvedPermissionRequest,
    ) -> Option<(&'static str, &'static str, bool)> {
        let authorization = self.process.as_ref()?;
        let exact = request.run_id() == self.run_id
            && request.requested_lifetime() == GrantLifetime::Once
            && request.requested_scopes().len() == 1
            && request
                .requested_scopes()
                .first()
                .is_some_and(|scope| scope == PROCESS_EXECUTE_SCOPE)
            && request.resources().len() == 1
            && request.resources().first().is_some_and(|resource| {
                resource.scope() == PROCESS_EXECUTE_SCOPE
                    && authorization.authorizes_resource(resource.canonical_resource())
            })
            && request.capability().capability_id == PROCESS_EXECUTE_CAPABILITY_ID
            && request.capability().contract_version == PROCESS_EXECUTE_CONTRACT_VERSION
            && request.critical_actions().is_empty();
        exact.then_some((
            PROCESS_HOST_POLICY_PROFILE,
            USER_EXECUTE_POLICY_PROFILE,
            self.allow_execute,
        ))
    }

    fn authorized_terminal_profiles(
        &self,
        request: &ResolvedPermissionRequest,
    ) -> Option<(&'static str, &'static str, bool)> {
        let authorization = self.process.as_ref()?;
        let operation = TerminalOperation::from_capability(&request.capability().capability_id)?;
        let scope = if operation == TerminalOperation::Start {
            PROCESS_EXECUTE_SCOPE
        } else {
            TERMINAL_SCOPE
        };
        let exact = terminal_supported()
            && request.run_id() == self.run_id
            && request.requested_lifetime() == GrantLifetime::Once
            && request.capability().contract_version == TERMINAL_VERSION
            && request.requested_scopes().len() == 1
            && request
                .requested_scopes()
                .first()
                .is_some_and(|s| s == scope)
            && request.resources().len() == 1
            && request.resources().first().is_some_and(|resource| {
                resource.scope() == scope
                    && if operation == TerminalOperation::Start {
                        authorization.authorizes_resource(resource.canonical_resource())
                    } else {
                        resolve_terminal_session(resource.canonical_resource()).is_ok()
                    }
            })
            && request.critical_actions().is_empty();
        exact.then_some((
            TERMINAL_HOST_POLICY_PROFILE,
            USER_EXECUTE_POLICY_PROFILE,
            self.allow_execute,
        ))
    }

    fn authorized_web_search_profiles(
        &self,
        request: &ResolvedPermissionRequest,
    ) -> Option<(&'static str, &'static str, bool)> {
        let enabled = self.process.as_ref()?.web_search_enabled();
        let exact = enabled
            && request.run_id() == self.run_id
            && request.requested_lifetime() == GrantLifetime::Once
            && request.requested_scopes().len() == 1
            && request
                .requested_scopes()
                .first()
                .is_some_and(|scope| scope == WEB_SEARCH_SCOPE)
            && request.resources().len() == 1
            && request.resources().first().is_some_and(|resource| {
                resource.scope() == WEB_SEARCH_SCOPE
                    && resolve_web_search_query(resource.canonical_resource()).is_ok()
            })
            && request.capability().capability_id == WEB_SEARCH_CAPABILITY_ID
            && request.capability().contract_version == WEB_SEARCH_CONTRACT_VERSION
            && request.critical_actions().is_empty();
        exact.then_some((
            WEB_SEARCH_HOST_POLICY_PROFILE,
            USER_EXECUTE_POLICY_PROFILE,
            self.allow_execute,
        ))
    }
}

fn policy_source(kind: PolicySourceKind, id: &str, profile: &str) -> PolicySource {
    PolicySource {
        kind,
        id: id.to_owned(),
        digest: sha256_digest(profile.as_bytes()),
    }
}

fn sha256_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    format!("sha256:{encoded}")
}

struct HostEventFactory;

impl EventFactory for HostEventFactory {
    fn create_metadata(&mut self, state: &RunState) -> Result<EventMetadata, EventFactoryError> {
        let sequence = state
            .journal_sequence
            .checked_add(1)
            .ok_or_else(|| EventFactoryError::new("sequence_overflow"))?;
        let recorded_at = now_rfc3339().map_err(|_| EventFactoryError::new("clock_failure"))?;
        Ok(EventMetadata {
            event_id: format!("event-{}-{sequence}", state.run_id),
            recorded_at,
        })
    }
}

fn now_rfc3339() -> Result<String, PublicRunError> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|_| PublicRunError::Internal)
}

fn host_os() -> Result<OperatingSystem, PublicRunError> {
    match env::consts::OS {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" => Ok(OperatingSystem::Macos),
        "windows" => Ok(OperatingSystem::Windows),
        _ => Err(PublicRunError::Configuration),
    }
}

fn host_arch() -> Result<Architecture, PublicRunError> {
    match env::consts::ARCH {
        "x86_64" => Ok(Architecture::X86_64),
        "aarch64" => Ok(Architecture::Aarch64),
        _ => Err(PublicRunError::Configuration),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use tempfile::tempdir;
    use xgen_domain::{CriticalAction, ResourceSelector};
    use xgen_policy::PermissionRequestResolver;

    use super::*;

    #[test]
    fn discovery_execution_profile_binds_contracts_and_keeps_legacy_profile() {
        let root = tempdir().unwrap();
        let workspace =
            WorkspaceRoot::open_ambient(root.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let catalog = LocalReadCatalog::build(&workspace, &[], &[".".into()]).unwrap();
        assert_eq!(
            execution_profile_with_discovery(
                &workspace,
                &catalog,
                None,
                &graph_discovery::Snapshots::new(),
                &crate::http_read::Connections::new(),
                &crate::http_read::BearerOverrides::new(),
                None,
            )
            .unwrap(),
            local_execution_profile_digest(&workspace, &catalog, None).unwrap()
        );
        let first = graph_discovery::Snapshots::from([("assets".into(), "a".repeat(64))]);
        let second = graph_discovery::Snapshots::from([("calendar".into(), "b".repeat(64))]);
        assert_ne!(
            execution_profile_with_discovery(
                &workspace,
                &catalog,
                None,
                &first,
                &crate::http_read::Connections::new(),
                &crate::http_read::BearerOverrides::new(),
                None,
            )
            .unwrap(),
            execution_profile_with_discovery(
                &workspace,
                &catalog,
                None,
                &second,
                &crate::http_read::Connections::new(),
                &crate::http_read::BearerOverrides::new(),
                None,
            )
            .unwrap()
        );
        let discovery = DiscoveryCatalog::saved(first).unwrap();
        let specs = discovery_specs(&discovery).unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].0.metadata.id, graph_discovery::SEARCH);
        assert_eq!(specs[1].0.metadata.id, graph_discovery::DESCRIBE);
    }

    #[test]
    fn provider_explanation_attaches_only_to_provider_side_refusals() {
        let refusal = || {
            ProviderRejection::from_response(
                401,
                br#"{"error":{"message":"bad key","type":"authentication_error"}}"#,
                None,
            )
        };
        let rejected = |reason| LocalCommandResult::Rejected {
            run_id: "run".to_owned(),
            reason,
            provider: None,
        };
        let slot = Arc::new(Mutex::new(Some(refusal())));
        let result = with_provider_rejection(
            rejected(RejectionReason::ModelRejected(
                ModelCallRejectionReason::ProviderRejected,
            )),
            &slot,
        );
        assert_eq!(
            result,
            LocalCommandResult::Rejected {
                run_id: "run".to_owned(),
                reason: RejectionReason::ModelRejected(ModelCallRejectionReason::ProviderRejected),
                provider: Some(refusal()),
            }
        );
        assert!(slot.lock().unwrap().is_none());

        // A schema failure is the model's answer, not a provider refusal; a stale note is dropped.
        let slot = Arc::new(Mutex::new(Some(refusal())));
        let invalid = rejected(RejectionReason::ModelRejected(
            ModelCallRejectionReason::PlannerInvalidResponse,
        ));
        assert_eq!(with_provider_rejection(invalid.clone(), &slot), invalid);
        assert!(slot.lock().unwrap().is_none());
        assert_eq!(
            provider_rejection_hint(&refusal()),
            "The provider refused the API key. Run xgen model setup --name PROFILE to enter a new key locally (xgen model list shows profile names); never paste keys into chat."
        );
    }

    #[test]
    fn http_profile_pins_override_references_and_keeps_default_binding() {
        let root = tempdir().unwrap();
        let workspace =
            WorkspaceRoot::open_ambient(root.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let catalog = LocalReadCatalog::build(&workspace, &[], &[".".into()]).unwrap();
        let snapshots = graph_discovery::Snapshots::from([("sample".into(), "a".repeat(64))]);
        let connections = crate::http_read::Connections::from([("sample".into(), serde_json::from_value(json!({"format_version":1,"base_url":"https://example.test","allow_get":true,"bearer_env":null,"credential_ref":null})).unwrap())]);
        let profile = |overrides: &crate::http_read::BearerOverrides| {
            execution_profile_with_discovery(
                &workspace,
                &catalog,
                None,
                &snapshots,
                &connections,
                overrides,
                None,
            )
            .unwrap()
        };
        let first =
            crate::http_read::BearerOverrides::from([("sample".into(), "REQUEST_A".into())]);
        let second =
            crate::http_read::BearerOverrides::from([("sample".into(), "REQUEST_B".into())]);
        assert_ne!(profile(&first), profile(&second));
        assert_ne!(
            profile(&first),
            profile(&crate::http_read::BearerOverrides::new())
        );
        let saved = DiscoveryCatalog::saved(snapshots)
            .unwrap()
            .with_connections(connections)
            .unwrap();
        assert_eq!(
            saved.adapter(crate::http_read::READ).binding(),
            saved
                .clone()
                .with_bearer_overrides(crate::http_read::BearerOverrides::new())
                .unwrap()
                .adapter(crate::http_read::READ)
                .binding()
        );
    }

    #[test]
    fn manifest_budget_extends_only_the_agent_loop() {
        assert_eq!(
            manifest_budget(true, None).unwrap(),
            ManifestBudget::workspace_discovery()
        );
        assert_eq!(
            manifest_budget(true, Some(64)).unwrap(),
            ManifestBudget::with_model_turns(64).unwrap()
        );
        assert_eq!(
            manifest_budget(false, None).unwrap(),
            ManifestBudget::default()
        );
        assert!(matches!(
            manifest_budget(false, Some(64)),
            Err(PublicRunError::Configuration)
        ));
        assert!(matches!(
            manifest_budget(true, Some(0)),
            Err(PublicRunError::Configuration)
        ));
    }

    #[test]
    fn goal_bound_counts_utf8_bytes_without_truncation() {
        for unit in ["a", "한", "🧪"] {
            let mut goal = unit.repeat(MAX_GOAL_BYTES / unit.len());
            goal.push_str(&"x".repeat(MAX_GOAL_BYTES - goal.len()));
            let original = goal.clone();
            assert!(validate_goal(&goal).is_ok());
            assert_eq!(goal, original);
            goal.push('x');
            assert!(matches!(
                validate_goal(&goal),
                Err(PublicRunError::Configuration)
            ));
        }
        assert!(validate_goal("").is_err());
        assert!(validate_goal("valid\0invalid").is_err());
    }

    #[test]
    fn local_route_profile_gate_accepts_new_occurrences_and_legacy_resume_profiles() {
        assert!(local_profile_matches_effect_kind(
            true,
            PlannedExecutionProfile::LocalSyncOnceOccurrenceV1
        ));
        assert!(local_profile_matches_effect_kind(
            true,
            PlannedExecutionProfile::LocalSyncOnceV1
        ));
        assert!(local_profile_matches_effect_kind(
            false,
            PlannedExecutionProfile::LocalSyncReadOnlyOccurrenceV1
        ));
        assert!(local_profile_matches_effect_kind(
            false,
            PlannedExecutionProfile::LocalSyncReadOnlyV1
        ));
        assert!(!local_profile_matches_effect_kind(
            true,
            PlannedExecutionProfile::LocalSyncReadOnlyOccurrenceV1
        ));
        assert!(!local_profile_matches_effect_kind(
            false,
            PlannedExecutionProfile::LocalSyncOnceV1
        ));
    }

    #[test]
    fn schema_violating_probe_answer_is_reported_as_chat_completions_incompatible() {
        let error =
            map_compatibility_check_failure(OpenAiCompatibilityCheckFailure::InvalidResponse);
        assert_eq!(error.code(), "chat_completions_incompatible");
        assert_eq!(error.exit_code(), 65);
        // The catalog stage keeps its own class; the two stages must not share a code string.
        assert_ne!(error.code(), ModelCheckError::InvalidResponse.code());
    }

    #[test]
    fn inference_limits_default_to_the_measured_local_budget() {
        let limits = InferenceLimits::default();
        assert_eq!(limits.timeout(), Duration::from_secs(300));
        assert_eq!(limits.max_output_tokens(), 1_024);
    }

    #[test]
    fn inference_limits_reject_values_outside_the_provider_bounds() {
        assert!(InferenceLimits::new(Duration::from_secs(0), 1_024).is_err());
        assert!(InferenceLimits::new(Duration::from_secs(3_601), 1_024).is_err());
        assert!(InferenceLimits::new(Duration::from_secs(300), 0).is_err());
        assert!(InferenceLimits::new(Duration::from_secs(300), 65_537).is_err());
        assert!(InferenceLimits::new(Duration::from_secs(1), 1).is_ok());
        assert!(InferenceLimits::new(Duration::from_secs(3_600), 65_536).is_ok());
    }

    #[test]
    fn probe_and_planner_follow_the_profile_limits_and_stay_digest_identical() {
        let limits = InferenceLimits::new(Duration::from_secs(300), 2_048).unwrap();
        let probe = compatibility_probe_config(
            "http://127.0.0.1:1/v1",
            "model",
            "tokenizer",
            limits,
            RequestOptions::default(),
        )
        .unwrap();
        let production = planner_config(
            "http://127.0.0.1:1/v1",
            DEFAULT_PLANNER_ID,
            "model",
            "tokenizer",
            limits,
            RequestOptions::default(),
            false,
        )
        .unwrap();
        assert_eq!(
            probe.request_profile_digest(),
            production.request_profile_digest()
        );

        let other = InferenceLimits::new(Duration::from_secs(60), 2_048).unwrap();
        let shorter = planner_config(
            "http://127.0.0.1:1/v1",
            DEFAULT_PLANNER_ID,
            "model",
            "tokenizer",
            other,
            RequestOptions::default(),
            false,
        )
        .unwrap();
        assert_ne!(
            production.request_profile_digest(),
            shorter.request_profile_digest(),
            "timeout is a committed request-profile input, so a different limit is a different profile"
        );
    }

    #[test]
    fn compatibility_probe_config_matches_the_production_planner_profile() {
        let probe = compatibility_probe_config(
            "http://127.0.0.1:1/v1",
            "model",
            "tokenizer",
            InferenceLimits::default(),
            RequestOptions::default(),
        )
        .expect("probe config should validate");
        let production = planner_config(
            "http://127.0.0.1:1/v1",
            DEFAULT_PLANNER_ID,
            "model",
            "tokenizer",
            InferenceLimits::default(),
            RequestOptions::default(),
            false,
        )
        .expect("production config should validate");

        assert_eq!(
            probe.request_profile_digest(),
            production.request_profile_digest(),
            "probe must commit the same non-secret request semantics the production planner uses"
        );
    }

    #[test]
    fn explicit_wire_options_have_identical_probe_and_planner_digests() {
        use xgen_provider_openai::{ParameterStyle, ResponseFormat, ThinkingMode};
        for response_format in [
            ResponseFormat::JsonSchema,
            ResponseFormat::JsonObject,
            ResponseFormat::JsonSchemaAtomicJson,
        ] {
            for (thinking, parameter_style) in [
                ThinkingMode::Default,
                ThinkingMode::Disabled,
                ThinkingMode::Enabled,
                ThinkingMode::ChatTemplateDisabled,
            ]
            .into_iter()
            .flat_map(|thinking| {
                [ParameterStyle::Compatible, ParameterStyle::OpenAi]
                    .map(|parameter_style| (thinking, parameter_style))
            }) {
                let options = RequestOptions {
                    response_format,
                    thinking,
                    parameter_style,
                };
                let probe = compatibility_probe_config(
                    "https://provider.example/v1",
                    "model",
                    "tokenizer",
                    InferenceLimits::default(),
                    options,
                )
                .unwrap();
                let planner = planner_config(
                    "https://provider.example/v1",
                    DEFAULT_PLANNER_ID,
                    "model",
                    "tokenizer",
                    InferenceLimits::default(),
                    options,
                    false,
                )
                .unwrap();
                assert_eq!(
                    probe.request_profile_digest(),
                    planner.request_profile_digest()
                );
            }
        }
    }

    #[test]
    fn model_call_unknown_class_reaches_the_public_result_code() {
        // Journaled path: the driver carries the durable ModelCallUnknownReason.
        assert_eq!(
            map_driver_outcome(
                "run-unknown",
                DriverOutcome::ModelCallRecoveryRequired {
                    call_id: "model-call-x".to_owned(),
                    reason: ModelCallUnknownReason::Timeout,
                },
            )
            .unwrap(),
            LocalCommandResult::RecoveryRequired {
                run_id: "run-unknown".to_owned(),
                reason: RecoveryReason::ModelCallUnknown(ModelCallUnknownReason::Timeout),
            }
        );
        // Un-journaled planner port failures map onto the same durable classes.
        assert_eq!(
            map_driver_outcome(
                "run-unknown",
                DriverOutcome::PlannerUnavailable(PlannerPortFailure::Unavailable),
            )
            .unwrap(),
            LocalCommandResult::RecoveryRequired {
                run_id: "run-unknown".to_owned(),
                reason: RecoveryReason::ModelCallUnknown(
                    ModelCallUnknownReason::TransportUnavailable
                ),
            }
        );
        for (reason, code) in [
            (
                ModelCallUnknownReason::Timeout,
                "model_call_unknown.timeout",
            ),
            (
                ModelCallUnknownReason::TransportUnavailable,
                "model_call_unknown.transport_unavailable",
            ),
            (
                ModelCallUnknownReason::Interrupted,
                "model_call_unknown.interrupted",
            ),
        ] {
            assert_eq!(RecoveryReason::ModelCallUnknown(reason).code(), code);
        }
        assert_eq!(
            RecoveryReason::EffectOutcomeUnknown.code(),
            "effect_outcome_unknown"
        );
    }

    #[test]
    fn model_rejection_class_reaches_the_public_result_code() {
        // Journaled settlement path: the durable ModelCallRejectionReason must survive to the code.
        assert_eq!(
            map_driver_outcome(
                "run-model-rejection",
                DriverOutcome::ModelCallRejected(ModelCallRejectionReason::PlannerInvalidResponse),
            )
            .unwrap(),
            LocalCommandResult::Rejected {
                run_id: "run-model-rejection".to_owned(),
                reason: RejectionReason::ModelRejected(
                    ModelCallRejectionReason::PlannerInvalidResponse
                ),
                provider: None,
            }
        );
        // Un-journaled planner port failures map onto the same durable class names.
        assert_eq!(
            map_driver_outcome(
                "run-model-rejection",
                DriverOutcome::PlannerUnavailable(PlannerPortFailure::ProviderRejected),
            )
            .unwrap(),
            LocalCommandResult::Rejected {
                run_id: "run-model-rejection".to_owned(),
                reason: RejectionReason::ModelRejected(ModelCallRejectionReason::ProviderRejected),
                provider: None,
            }
        );
        for (reason, code) in [
            (
                ModelCallRejectionReason::PlannerInvalidResponse,
                "model_rejected.planner_invalid_response",
            ),
            (
                ModelCallRejectionReason::ProviderLimit,
                "model_rejected.provider_limit",
            ),
            (
                ModelCallRejectionReason::ProviderRejected,
                "model_rejected.provider_rejected",
            ),
            (
                ModelCallRejectionReason::ProposalRejected,
                "model_rejected.proposal_rejected",
            ),
            (
                ModelCallRejectionReason::MaterializationFailed,
                "model_rejected.materialization_failed",
            ),
            (
                ModelCallRejectionReason::StaleHead,
                "model_rejected.stale_head",
            ),
        ] {
            assert_eq!(RejectionReason::ModelRejected(reason).code(), code);
        }
    }

    #[test]
    fn proposal_rejection_class_reaches_the_public_result_code() {
        assert_eq!(
            map_driver_outcome(
                "run-proposal-rejection",
                DriverOutcome::ProposalRejected(ProposalRejection::InvocationInvalid),
            )
            .unwrap(),
            LocalCommandResult::Rejected {
                run_id: "run-proposal-rejection".to_owned(),
                reason: RejectionReason::ProposalRejected(ProposalRejection::InvocationInvalid),
                provider: None,
            }
        );
        assert_eq!(
            RejectionReason::ProposalRejected(ProposalRejection::InvocationInvalid).code(),
            "proposal_rejected.invocation_invalid"
        );
        assert_eq!(
            RejectionReason::ProposalRejected(ProposalRejection::CapabilityUnsupported).code(),
            "proposal_rejected.capability_unsupported"
        );
        assert_eq!(
            RejectionReason::ProposalRejected(ProposalRejection::ToolCallBudgetExhausted).code(),
            "proposal_rejected.tool_call_budget_exhausted"
        );
    }

    #[test]
    fn no_egress_consent_returns_before_workspace_or_state_access() {
        let request = LocalRunRequest {
            goal: "read a file".to_owned(),
            workspace: PathBuf::from("/definitely/not/a/workspace"),
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            planner_id: DEFAULT_PLANNER_ID.to_owned(),
            model: "model".to_owned(),
            tokenizer: "tokenizer".to_owned(),
            credential: None,
            inference_limits: InferenceLimits::default(),
            request_options: RequestOptions::default(),
            allow_files: vec!["README.md".to_owned()],
            allow_dirs: Vec::new(),
            allow_executables: Vec::new(),
            allow_remote_model_egress: false,
            allow_read: true,
            bearer_env_for: std::collections::BTreeMap::new(),
            allow_write: false,
            allow_execute: false,
            max_ticks: 32,
            max_model_turns: None,
            final_response_schema: None,
            completion_checks: None,
            conversation_responses: false,
            capabilities: Vec::new(),
            follow_ups: None,
        };
        assert_eq!(
            run_local(request).unwrap(),
            LocalCommandResult::Paused {
                run_id: None,
                reason: PauseReason::RemoteModelEgressConsentRequired,
            }
        );
    }

    #[test]
    fn reusable_process_session_is_bound_to_one_physical_workspace() {
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let specification = format!("test-helper={}", executable.display());
        let session = prepare_local_process_session(first.path(), [&specification]).unwrap();
        let first_workspace =
            WorkspaceRoot::open_ambient(first.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let second_workspace =
            WorkspaceRoot::open_ambient(second.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let first_identity = first_workspace.physical_identity().unwrap();
        let second_identity = second_workspace.physical_identity().unwrap();

        assert!(
            process_tooling(first.path(), first_identity.as_str(), &[], Some(&session))
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            process_tooling(second.path(), second_identity.as_str(), &[], Some(&session)),
            Err(PublicRunError::Configuration)
        ));
        assert!(!format!("{session:?}").contains(first.path().to_string_lossy().as_ref()));

        let ambiguous_request = LocalRunRequest {
            goal: "do not start".to_owned(),
            workspace: first.path().to_path_buf(),
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            planner_id: DEFAULT_PLANNER_ID.to_owned(),
            model: "model".to_owned(),
            tokenizer: "tokenizer".to_owned(),
            credential: None,
            inference_limits: InferenceLimits::default(),
            request_options: RequestOptions::default(),
            allow_files: Vec::new(),
            allow_dirs: vec![".".to_owned()],
            allow_executables: vec![specification],
            allow_remote_model_egress: false,
            allow_read: false,
            bearer_env_for: std::collections::BTreeMap::new(),
            allow_write: false,
            allow_execute: false,
            max_ticks: 32,
            max_model_turns: None,
            final_response_schema: None,
            completion_checks: None,
            conversation_responses: false,
            capabilities: Vec::new(),
            follow_ups: None,
        };
        assert!(matches!(
            run_local_with_process_session_progress(
                ambiguous_request,
                &session,
                |_| {},
                |_| DriverProgressControl::Continue,
            ),
            Err(PublicRunError::Configuration)
        ));
    }

    #[test]
    fn product_registry_is_bound_to_the_exact_workspace() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("README.md"), "fixture").unwrap();
        fs::create_dir(directory.path().join("src")).unwrap();
        let workspace =
            WorkspaceRoot::open_ambient(directory.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let exact_catalog =
            LocalReadCatalog::build(&workspace, &["README.md".to_owned()], &[]).unwrap();
        let product = local_tool_product(&workspace, &exact_catalog, None).unwrap();
        assert_eq!(product.capabilities.definitions().count(), 1);
        assert!(
            product
                .capabilities
                .instance("local.fs.builtin.v1")
                .is_some()
        );
        assert_eq!(product.adapters.len(), 1);
        assert!(format!("{:?}", product.verifiers).contains("verifier_count: 1"));

        let discovery_catalog =
            LocalReadCatalog::build(&workspace, &[], &[".".to_owned()]).unwrap();
        let discovery = local_tool_product(&workspace, &discovery_catalog, None).unwrap();
        assert_eq!(discovery.capabilities.definitions().count(), 7);
        assert_eq!(discovery.capabilities.instances().count(), 7);
        assert_eq!(discovery.adapters.len(), 7);
        assert!(format!("{:?}", discovery.verifiers).contains("verifier_count: 7"));
        let scoped_catalog = LocalReadCatalog::build(&workspace, &[], &["src".to_owned()]).unwrap();
        let scoped = local_tool_product(&workspace, &scoped_catalog, None).unwrap();
        let root_definitions = discovery
            .capabilities
            .definitions()
            .cloned()
            .collect::<Vec<_>>();
        let scoped_definitions = scoped
            .capabilities
            .definitions()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(root_definitions, scoped_definitions);
        assert_eq!(
            local_execution_profile_digest(&workspace, &discovery_catalog, None).unwrap(),
            local_execution_profile_digest(&workspace, &scoped_catalog, None).unwrap()
        );
        assert_ne!(
            discovery_catalog
                .workspace_authorization()
                .unwrap()
                .catalog_digest(),
            scoped_catalog
                .workspace_authorization()
                .unwrap()
                .catalog_digest()
        );

        let executable = std::env::current_exe().unwrap();
        let process_specification = format!("test-helper={}", executable.display());
        let process =
            ProcessTooling::build(directory.path(), WORKSPACE_ID, [&process_specification])
                .unwrap()
                .unwrap();
        let process_product =
            local_tool_product(&workspace, &discovery_catalog, Some(&process)).unwrap();
        let expected = if terminal_supported() { 12 } else { 8 };
        assert_eq!(process_product.capabilities.definitions().count(), expected);
        assert_eq!(process_product.capabilities.instances().count(), expected);
        assert_eq!(process_product.adapters.len(), expected);
        assert!(
            format!("{:?}", process_product.verifiers)
                .contains(&format!("verifier_count: {expected}"))
        );
        assert_eq!(
            filesystem_execution_profile_digest(&workspace, &discovery_catalog).unwrap(),
            local_execution_profile_digest(&workspace, &discovery_catalog, None).unwrap()
        );
        assert_ne!(
            local_execution_profile_digest(&workspace, &discovery_catalog, None).unwrap(),
            local_execution_profile_digest(&workspace, &discovery_catalog, Some(&process)).unwrap()
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn read_flag_approves_only_the_exact_catalog_request_shape() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("README.md"), "fixture").unwrap();
        let workspace =
            WorkspaceRoot::open_ambient(directory.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let catalog = AllowFileCatalog::new(&workspace.resolver(), ["README.md"]).unwrap();
        let mut approval = ExplicitLocalApproval {
            discovery: DiscoveryCatalog::saved(graph_discovery::Snapshots::new()).unwrap(),
            allow_read: true,
            allow_write: false,
            allow_execute: false,
            run_id: "run-0123456789abcdef0123456789abcdef".to_owned(),
            catalog: ApprovalCatalog::ExactFiles(catalog),
            process: None,
        };
        let ProtocolDocument::CapabilityDefinition(definition) =
            serde_json::from_str(include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.fs-read-text.json"
            ))
            .unwrap()
        else {
            panic!("fixture must be a CapabilityDefinition");
        };
        let definition = *definition;
        let resolver = PermissionRequestResolver::new(PassthroughResolver);
        let arguments = json!({"path": "workspace:primary/README.md"});

        let exact = resolver
            .resolve_invocation(
                "request-1",
                "run-0123456789abcdef0123456789abcdef",
                "step-1",
                &definition,
                &arguments,
                GrantLifetime::Once,
            )
            .unwrap();
        assert!(matches!(
            approval.decide(exact.permission_request()).unwrap(),
            ApprovalDecision::Approved(_)
        ));

        let wrong_lifetime = resolver
            .resolve_invocation(
                "request-2",
                "run-0123456789abcdef0123456789abcdef",
                "step-1",
                &definition,
                &arguments,
                GrantLifetime::Run,
            )
            .unwrap();
        assert!(matches!(
            approval
                .decide(wrong_lifetime.permission_request())
                .unwrap(),
            ApprovalDecision::Denied
        ));

        let mut extra_resource_definition = definition.clone();
        extra_resource_definition
            .spec
            .effect
            .resource_selectors
            .push(ResourceSelector {
                scope: "filesystem.metadata".to_owned(),
                argument_pointer: "/path".to_owned(),
            });
        let extra_resource = resolver
            .resolve_invocation(
                "request-3",
                "run-0123456789abcdef0123456789abcdef",
                "step-1",
                &extra_resource_definition,
                &arguments,
                GrantLifetime::Once,
            )
            .unwrap();
        assert!(matches!(
            approval
                .decide(extra_resource.permission_request())
                .unwrap(),
            ApprovalDecision::Denied
        ));

        let mut critical_definition = definition;
        critical_definition
            .spec
            .effect
            .critical_actions
            .push(CriticalAction::ExternalPublishOrMessage);
        let critical = resolver
            .resolve_invocation(
                "request-4",
                "run-0123456789abcdef0123456789abcdef",
                "step-1",
                &critical_definition,
                &arguments,
                GrantLifetime::Once,
            )
            .unwrap();
        assert!(matches!(
            approval.decide(critical.permission_request()).unwrap(),
            ApprovalDecision::Denied
        ));
    }

    #[test]
    fn execute_flag_approves_only_the_exact_process_catalog_request_shape() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("README.md"), "fixture").unwrap();
        let executable = std::env::current_exe().unwrap();
        let specification = format!("test-helper={}", executable.display());
        let process = ProcessTooling::build(directory.path(), WORKSPACE_ID, [&specification])
            .unwrap()
            .unwrap();
        let filesystem_workspace =
            WorkspaceRoot::open_ambient(directory.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let filesystem_catalog =
            AllowFileCatalog::new(&filesystem_workspace.resolver(), ["README.md"]).unwrap();
        let mut approval = ExplicitLocalApproval {
            discovery: DiscoveryCatalog::saved(graph_discovery::Snapshots::new()).unwrap(),
            allow_read: false,
            allow_write: false,
            allow_execute: false,
            run_id: "run-0123456789abcdef0123456789abcdef".to_owned(),
            catalog: ApprovalCatalog::ExactFiles(filesystem_catalog),
            process: Some(process.authorization().clone()),
        };
        let ProtocolDocument::CapabilityDefinition(definition) =
            serde_json::from_str(include_str!(
                "../../../protocol/fixtures/v1alpha1/valid/capability-definition.process-execute.json"
            ))
            .unwrap()
        else {
            panic!("fixture must be a CapabilityDefinition");
        };
        let resolver = PermissionRequestResolver::new(process.workspace().resolver());
        let arguments = json!({
            "executable": "test-helper",
            "args": [],
            "cwd": ".",
            "env": {},
            "timeoutMs": 30000,
            "maxOutputBytes": 32768
        });
        let exact = resolver
            .resolve_invocation(
                "request-1",
                "run-0123456789abcdef0123456789abcdef",
                "step-1",
                &definition,
                &arguments,
                GrantLifetime::Once,
            )
            .unwrap();
        assert!(matches!(
            approval.decide(exact.permission_request()).unwrap(),
            ApprovalDecision::Pending
        ));
        approval.allow_execute = true;
        assert!(matches!(
            approval.decide(exact.permission_request()).unwrap(),
            ApprovalDecision::Approved(_)
        ));

        let wrong_lifetime = resolver
            .resolve_invocation(
                "request-2",
                "run-0123456789abcdef0123456789abcdef",
                "step-1",
                &definition,
                &arguments,
                GrantLifetime::Run,
            )
            .unwrap();
        assert!(matches!(
            approval
                .decide(wrong_lifetime.permission_request())
                .unwrap(),
            ApprovalDecision::Denied
        ));
    }

    #[test]
    fn search_approval_requires_catalogued_backend_exact_query_and_once_lifetime() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("README.md"), "fixture").unwrap();
        let executable = std::env::current_exe().unwrap();
        let specification = format!("openserp={}", executable.display());
        let process = ProcessTooling::build(directory.path(), WORKSPACE_ID, [&specification])
            .unwrap()
            .unwrap();
        let workspace =
            WorkspaceRoot::open_ambient(directory.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let catalog = AllowFileCatalog::new(&workspace.resolver(), ["README.md"]).unwrap();
        let mut approval = ExplicitLocalApproval {
            discovery: DiscoveryCatalog::saved(graph_discovery::Snapshots::new()).unwrap(),
            allow_read: true,
            allow_write: false,
            allow_execute: false,
            run_id: "run-0123456789abcdef0123456789abcdef".to_owned(),
            catalog: ApprovalCatalog::ExactFiles(catalog),
            process: Some(process.authorization().clone()),
        };
        let (definition, instance) = web_search_spec(process.workspace()).unwrap().unwrap();
        assert_eq!(instance.data_boundary, DataBoundary::External);
        let resolver = PermissionRequestResolver::new(PassthroughResolver);
        for query in ["English docs", "한국어 공식 문서"] {
            let arguments = json!({"query": query, "maxResults": 2});
            let exact = resolver
                .resolve_invocation(
                    "request-1",
                    &approval.run_id,
                    "step-1",
                    &definition,
                    &arguments,
                    GrantLifetime::Once,
                )
                .unwrap();
            approval.allow_execute = false;
            assert!(matches!(
                approval.decide(exact.permission_request()).unwrap(),
                ApprovalDecision::Pending
            ));
            approval.allow_execute = true;
            assert!(matches!(
                approval.decide(exact.permission_request()).unwrap(),
                ApprovalDecision::Approved(_)
            ));
            let run_lifetime = resolver
                .resolve_invocation(
                    "request-2",
                    &approval.run_id,
                    "step-1",
                    &definition,
                    &arguments,
                    GrantLifetime::Run,
                )
                .unwrap();
            assert!(matches!(
                approval.decide(run_lifetime.permission_request()).unwrap(),
                ApprovalDecision::Denied
            ));
            approval.process = None;
            assert!(matches!(
                approval.decide(exact.permission_request()).unwrap(),
                ApprovalDecision::Denied
            ));
            approval.process = Some(process.authorization().clone());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_approval_is_catalogued_exact_once_and_execute_gated() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("README.md"), "fixture").unwrap();
        let specification = format!("helper={}", std::env::current_exe().unwrap().display());
        let process = ProcessTooling::build(directory.path(), WORKSPACE_ID, [&specification])
            .unwrap()
            .unwrap();
        let workspace =
            WorkspaceRoot::open_ambient(directory.path(), WorkspaceId::new(WORKSPACE_ID).unwrap())
                .unwrap();
        let mut approval = ExplicitLocalApproval {
            discovery: DiscoveryCatalog::saved(graph_discovery::Snapshots::new()).unwrap(),
            allow_read: true,
            allow_write: true,
            allow_execute: false,
            run_id: "run-0123456789abcdef0123456789abcdef".to_owned(),
            catalog: ApprovalCatalog::ExactFiles(
                AllowFileCatalog::new(&workspace.resolver(), ["README.md"]).unwrap(),
            ),
            process: Some(process.authorization().clone()),
        };
        let resolver = PermissionRequestResolver::new(PassthroughResolver);
        for (definition, _) in terminal_specs(process.workspace()).unwrap() {
            let arguments = if definition.metadata.id == TerminalOperation::Start.capability_id() {
                json!({"executable":"process:primary/executables/helper"})
            } else {
                json!({"sessionId":format!("pty-{}", "a".repeat(64))})
            };
            let request = resolver
                .resolve_invocation(
                    "request-1",
                    &approval.run_id,
                    "step-1",
                    &definition,
                    &arguments,
                    GrantLifetime::Once,
                )
                .unwrap();
            approval.allow_execute = false;
            assert!(matches!(
                approval.decide(request.permission_request()).unwrap(),
                ApprovalDecision::Pending
            ));
            approval.allow_execute = true;
            assert!(matches!(
                approval.decide(request.permission_request()).unwrap(),
                ApprovalDecision::Approved(_)
            ));
            let broad = resolver
                .resolve_invocation(
                    "request-2",
                    &approval.run_id,
                    "step-1",
                    &definition,
                    &arguments,
                    GrantLifetime::Run,
                )
                .unwrap();
            assert!(matches!(
                approval.decide(broad.permission_request()).unwrap(),
                ApprovalDecision::Denied
            ));
            approval.process = None;
            assert!(matches!(
                approval.decide(request.permission_request()).unwrap(),
                ApprovalDecision::Denied
            ));
            approval.process = Some(process.authorization().clone());
        }
    }

    struct PassthroughResolver;

    impl ResourceResolver for PassthroughResolver {
        fn resolve(
            &self,
            _scope: &str,
            resource: &str,
        ) -> Result<String, ResourceResolutionFailure> {
            Ok(resource.to_owned())
        }
    }
}
