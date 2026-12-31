//! Sovereign, pure-Rust ad-blocking and content filtering engine modeled on uBlock Origin.
//! Provides network request interception, cosmetic element hiding, and scriptlet defusers.

#![forbid(unsafe_code)]

pub mod cosmetic;
pub mod cosmetic_rules;
pub mod engine;
pub mod filter;
pub mod matcher;
pub mod parser;
pub mod privacy_shield;
pub mod rulesets;
pub mod scriptlets;

pub use cosmetic_rules::{
    CnameUncloakMatch, CnameUncloaker, DomainCondition, DomainTrie, ExtendedAdBlockEngine,
    ExtendedCosmeticKind, ExtendedCosmeticRule, ExtendedNetworkRule, ExtendedResourceType,
    NetworkDecision, NetworkRequest, RemoveParamMatcher, ScriptletCall, ScriptletRegistry,
};

pub use engine::AdBlockEngine;
pub use filter::{ContentType, CosmeticRule, FilterAction, FilterRule, NetworkRule};
pub use parser::{parse_filter_list, parse_line};
pub use privacy_shield::{
    AudioContextNormalizedProps, BlockedBloomFilter256, BloomFilter256, BouncePurgeSummary,
    BounceTrackerRecord, BounceTrackingDefender, CanvasNoiseSeed, CnameCacheEntry,
    CnameResolutionResult, CnameResolver, CnameUncloaker as ShieldCnameUncloaker,
    CosmeticFilterEngine, CosmeticRule as ShieldCosmeticRule, CosmeticRuleKind, CssMatchTarget,
    DocumentExceptionFlags, DomNode, DomainSet, FilterTokenIndex, FingerprintDefense,
    FingerprintTier, FontEnumerationFilter, HeaderCheck, InMemoryCnameResolver, MatchDecision,
    NavigatorSpoofProfile, NavigationHop, NetworkRule as ShieldNetworkRule, PageCosmeticBundle,
    ParsedUrlView, PrivacyShieldCoordinator, ProceduralAction, ProceduralEvaluator,
    ProceduralSelector, ProceduralStep, PublicSuffixMatcher, RawNavigatorSnapshot, RedirectChain,
    RedirectDirective, RedirectKind, RegexCompileError, RemoveParamSpec, RequestContext,
    ResourceTypeMask, RuleAction, ScreenMetricsProfile, ShieldEngineStats, ShieldFilterEngine,
    ShieldHostTrie, ShieldPattern, ShieldRegex, ShieldTelemetry, SipHash24, SplitMix64,
    StorageAccessKind, StoragePurgeDecision, StripUrlOutcome, SubresourceShieldOutcome,
    SurrogateRegistry, SurrogateResource, script_surrogate, TextPattern, UrlTrackerStripper, WebAudioNoiseProfile,
    WebGlSpoofProfile, Xoshiro256PlusPlus,
};
