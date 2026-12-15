#![forbid(unsafe_code)]

//! Sovereign Multi-Process Tab Isolation IPC, Site Isolation, Downloads,
//! Reader Mode & Find-in-Page (`nirvana_ipc`).

pub mod downloads;
pub mod extensions_mv3;
pub mod isolation;
pub mod protocol;
pub mod reader_find;

pub use extensions_mv3::{
    BackgroundServiceWorkerSpec, ContentScriptInjectionPlan, ContentScriptScheduler,
    ContentScriptSpec, CspDirective, DnrAction, DnrCondition, DnrEvaluationResult,
    DnrMatchFeedback, DnrQuotaConfig, DnrRegex, DnrRequestContext, DnrRule, DnrRuleEngine,
    DnrRulesetKind, DnrStaticRulesetManifestEntry, DnrTerminalDecision, DomainType,
    DynamicContentScript, ExecutionContextKind, ExecutionWorld, ExtensionActionSpec,
    ExtensionApiTarget, ExtensionCommandSpec, ExtensionId, ExtensionMessageBus,
    ExtensionRegistry, ExtensionState, ExtensionStorageArea, ExtensionStorageManager,
    ExternallyConnectableSpec, FrameNavigationContext, HeaderCondition, HeaderOperation,
    HostPattern, HostPermissionSet, InjectionEntry, InstalledExtension, IsolatedWorldAccessKind,
    IsolatedWorldDecision, IsolatedWorldGuard, MatchPattern, MatchScheme, MessageEndpoint,
    MessagePort, MessageSender, ModifyHeaderInfo, Mv3CspPolicy, Mv3Error, Mv3ExtensionRuntime,
    Mv3Manifest, Mv3Result, Mv3Value, Mv3Version, OneShotMessage, OneShotResponse,
    ParsedExtensionUrl, Permission, PermissionChangeEvent, PortDisconnectReason, PortEvent,
    PortId, PortPattern, PortState, QueryKeyValue, QueryTransform, RedirectSpec, RequestMethod,
    ResourceType, RunAt, RuntimeTelemetry, SecurityAuditEvent, ServiceWorkerLifecycle,
    ServiceWorkerState, ServiceWorkerWakeReason, StorageAccessLevel, StorageAreaKind,
    StorageChange, StorageChangeEvent, StorageQuotaConfig, UrlTransform,
    WebAccessibleResourceEntry,
};
