#![forbid(unsafe_code)]

//! Native Multi-Engine Search & SERP Extraction Pipeline for `nirvana_net`.
//!
//! Provides authentic Chrome Mobile request construction, strict per-provider
//! fallback chains (never silently substituting DuckDuckGo for Google), tracking
//! URL unwrapping, bot-wall / JS-challenge detection, resilient pure-Rust HTML/XML/JSON
//! SERP extraction across Google, Startpage, Brave, Bing, DuckDuckGo, and Ecosia,
//! mobile-bounded (`100vw`) SERP HTML rendering, and live execution via
//! [`crate::client::shared`].

use crate::chrome_net_zstd::{
    ChromeHeaderBuilder, ClientHintsProfile, FetchDestination, FetchMode,
};
use crate::client::{self, ClientError, IpFamily, Options};
use nirvana_url::Url;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::time::Duration;

// ============================================================================
// SECTION 1: PROVIDER IDENTITY, QUERY CONFIGURATION, REGIONS, AND ERRORS
// ============================================================================

/// Supported search engine providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SearchProvider {
    /// Google Search (`www.google.com`).
    Google,
    /// Brave Search (`search.brave.com`).
    Brave,
    /// Microsoft Bing (`www.bing.com`).
    Bing,
    /// DuckDuckGo (`html.duckduckgo.com` / `lite.duckduckgo.com`).
    DuckDuckGo,
    /// Ecosia (`www.ecosia.org`).
    Ecosia,
    /// Startpage (`www.startpage.com`, Google-syndicated privacy proxy).
    Startpage,
}

impl SearchProvider {
    /// Returns every supported search provider in canonical UI order.
    pub const fn all() -> &'static [Self] {
        &[
            Self::Google,
            Self::Brave,
            Self::Bing,
            Self::DuckDuckGo,
            Self::Ecosia,
            Self::Startpage,
        ]
    }

    /// Stable lowercase identifier used in URLs, preferences, and switcher links.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Brave => "brave",
            Self::Bing => "bing",
            Self::DuckDuckGo => "duckduckgo",
            Self::Ecosia => "ecosia",
            Self::Startpage => "startpage",
        }
    }

    /// Human-readable brand name.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::Brave => "Brave Search",
            Self::Bing => "Bing",
            Self::DuckDuckGo => "DuckDuckGo",
            Self::Ecosia => "Ecosia",
            Self::Startpage => "Startpage",
        }
    }

    /// Honest attribution label rendered on the SERP header.
    pub const fn attribution_label(self) -> &'static str {
        match self {
            Self::Google => "Google Search",
            Self::Brave => "Results via Brave Search",
            Self::Bing => "Bing Search",
            Self::DuckDuckGo => "DuckDuckGo Search",
            Self::Ecosia => "Ecosia Search",
            Self::Startpage => "Startpage (Google Index)",
        }
    }

    /// Primary HTTPS origin for this provider.
    pub const fn primary_origin(self) -> &'static str {
        match self {
            Self::Google => "https://www.google.com",
            Self::Brave => "https://search.brave.com",
            Self::Bing => "https://www.bing.com",
            Self::DuckDuckGo => "https://html.duckduckgo.com",
            Self::Ecosia => "https://www.ecosia.org",
            Self::Startpage => "https://www.startpage.com",
        }
    }

    /// Brand accent hex color for mobile SERP UI chrome.
    pub const fn accent_color(self) -> &'static str {
        match self {
            Self::Google => "#1a73e8",
            Self::Brave => "#fb542b",
            Self::Bing => "#00809d",
            Self::DuckDuckGo => "#de5833",
            Self::Ecosia => "#3f8f47",
            Self::Startpage => "#6573ff",
        }
    }

    /// Short compact badge label.
    pub const fn badge_text(self) -> &'static str {
        match self {
            Self::Google => "G",
            Self::Brave => "B",
            Self::Bing => "b",
            Self::DuckDuckGo => "D",
            Self::Ecosia => "E",
            Self::Startpage => "S",
        }
    }

    /// Parses a provider identifier (case-insensitive, supports common aliases).
    pub fn from_str_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "google" | "g" | "google.com" => Some(Self::Google),
            "brave" | "brave-search" | "search.brave.com" => Some(Self::Brave),
            "bing" | "bing.com" | "microsoft" => Some(Self::Bing),
            "duckduckgo" | "ddg" | "duck" | "duckduckgo.com" => Some(Self::DuckDuckGo),
            "ecosia" | "ecosia.org" => Some(Self::Ecosia),
            "startpage" | "sp" | "startpage.com" => Some(Self::Startpage),
            _ => None,
        }
    }

    /// Infers a search provider from a hostname.
    pub fn from_host(host: &str) -> Option<Self> {
        let lower = host.trim().to_ascii_lowercase();
        if lower == "google.com" || lower.ends_with(".google.com") || lower.starts_with("www.google.") {
            Some(Self::Google)
        } else if lower == "search.brave.com" || lower.ends_with(".brave.com") {
            Some(Self::Brave)
        } else if lower == "bing.com" || lower.ends_with(".bing.com") {
            Some(Self::Bing)
        } else if lower == "duckduckgo.com" || lower.ends_with(".duckduckgo.com") {
            Some(Self::DuckDuckGo)
        } else if lower == "ecosia.org" || lower.ends_with(".ecosia.org") {
            Some(Self::Ecosia)
        } else if lower == "startpage.com" || lower.ends_with(".startpage.com") {
            Some(Self::Startpage)
        } else {
            None
        }
    }

    /// Returns the strictly scoped per-engine resolution chain.
    ///
    /// **Invariant**: Google NEVER falls back to DuckDuckGo, Bing, Brave, or Ecosia.
    /// Google only falls back through `GoogleDirect` -> `GoogleMobileHtml` (`gbv=1`)
    /// -> `StartpageSyndicated` (Google-syndicated index). All other providers stay
    /// strictly within their own endpoints.
    pub const fn resolution_chain(self) -> &'static [SearchResolutionStep] {
        match self {
            Self::Google => &[
                SearchResolutionStep::GoogleDirect,
                SearchResolutionStep::GoogleMobileHtml,
                SearchResolutionStep::StartpageSyndicated,
            ],
            Self::Brave => &[
                SearchResolutionStep::BraveDirectHtml,
                SearchResolutionStep::BraveAndroidHtml,
                SearchResolutionStep::BraveSuggestApi,
            ],
            Self::Bing => &[
                SearchResolutionStep::BingDirectHtml,
                SearchResolutionStep::BingRssXml,
            ],
            Self::DuckDuckGo => &[
                SearchResolutionStep::DuckDuckGoHtml,
                SearchResolutionStep::DuckDuckGoLite,
            ],
            Self::Ecosia => &[
                SearchResolutionStep::EcosiaDirectHtml,
                SearchResolutionStep::EcosiaMobileHtml,
            ],
            Self::Startpage => &[
                SearchResolutionStep::StartpageDirectHtml,
                SearchResolutionStep::StartpageLiteSearch,
            ],
        }
    }

    /// Checks whether `resolved_attribution` belongs to the allowed engine family
    /// for `self` (preventing silent cross-engine substitution such as DuckDuckGo
    /// masquerading as Google).
    pub const fn permits_attribution(self, resolved_attribution: Self) -> bool {
        match (self, resolved_attribution) {
            (Self::Google, Self::Google | Self::Startpage) => true,
            (a, b) => matches!(
                (a, b),
                (Self::Brave, Self::Brave)
                    | (Self::Bing, Self::Bing)
                    | (Self::DuckDuckGo, Self::DuckDuckGo)
                    | (Self::Ecosia, Self::Ecosia)
                    | (Self::Startpage, Self::Startpage)
            ),
        }
    }
}

impl fmt::Display for SearchProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Specific endpoint/mode tried during a search resolution chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchResolutionStep {
    /// Standard Google Chrome Mobile HTML SERP (`www.google.com/search`).
    GoogleDirect,
    /// Non-JS Google Mobile HTML (`www.google.com/search?gbv=1`).
    GoogleMobileHtml,
    /// Google-syndicated Startpage HTML (`www.startpage.com/sp/search`).
    StartpageSyndicated,
    /// Standard Brave Search web HTML (`search.brave.com/search?source=web`).
    BraveDirectHtml,
    /// Brave Android/lightweight HTML (`search.brave.com/search?source=android`).
    BraveAndroidHtml,
    /// Brave rich suggest JSON endpoint (`search.brave.com/api/suggest?rich=true`).
    BraveSuggestApi,
    /// Standard Bing HTML SERP (`www.bing.com/search`).
    BingDirectHtml,
    /// Bing RSS/XML SERP feed (`www.bing.com/search?format=rss`).
    BingRssXml,
    /// DuckDuckGo static HTML endpoint (`html.duckduckgo.com/html/`).
    DuckDuckGoHtml,
    /// DuckDuckGo ultra-light table endpoint (`lite.duckduckgo.com/lite/`).
    DuckDuckGoLite,
    /// Standard Ecosia HTML SERP (`www.ecosia.org/search?method=index`).
    EcosiaDirectHtml,
    /// Mobile Ecosia HTML SERP (`www.ecosia.org/search?tt=m`).
    EcosiaMobileHtml,
    /// Direct Startpage web HTML (`www.startpage.com/sp/search`).
    StartpageDirectHtml,
    /// Official Google Programmable Search JSON API (`www.googleapis.com/customsearch/v1`).
    GoogleCustomSearchApi,
    /// Alternate Startpage search endpoint (`www.startpage.com/do/dsearch`).
    StartpageLiteSearch,
}

impl SearchResolutionStep {
    /// Returns the underlying [`SearchProvider`] that actually serves this endpoint.
    pub const fn serving_provider(self) -> SearchProvider {
        match self {
            Self::GoogleDirect
            | Self::GoogleMobileHtml
            | Self::GoogleCustomSearchApi => SearchProvider::Google,
            Self::StartpageSyndicated
            | Self::StartpageDirectHtml
            | Self::StartpageLiteSearch => SearchProvider::Startpage,
            Self::BraveDirectHtml | Self::BraveAndroidHtml | Self::BraveSuggestApi => {
                SearchProvider::Brave
            }
            Self::BingDirectHtml | Self::BingRssXml => SearchProvider::Bing,
            Self::DuckDuckGoHtml | Self::DuckDuckGoLite => SearchProvider::DuckDuckGo,
            Self::EcosiaDirectHtml | Self::EcosiaMobileHtml => SearchProvider::Ecosia,
        }
    }

    /// Short human-readable description of this resolution step.
    pub const fn label(self) -> &'static str {
        match self {
            Self::GoogleDirect => "Google Search (Chrome Mobile)",
            Self::GoogleMobileHtml => "Google Mobile HTML (gbv=1)",
            Self::GoogleCustomSearchApi => "Google Programmable Search API",
            Self::StartpageSyndicated => "Startpage (Google-Syndicated Index)",
            Self::BraveDirectHtml => "Brave Search (Web HTML)",
            Self::BraveAndroidHtml => "Brave Search (Mobile HTML)",
            Self::BraveSuggestApi => "Brave Search (Rich Suggest JSON)",
            Self::BingDirectHtml => "Bing Search (Web HTML)",
            Self::BingRssXml => "Bing Search (RSS XML)",
            Self::DuckDuckGoHtml => "DuckDuckGo (HTML)",
            Self::DuckDuckGoLite => "DuckDuckGo (Lite)",
            Self::EcosiaDirectHtml => "Ecosia (Web HTML)",
            Self::EcosiaMobileHtml => "Ecosia (Mobile HTML)",
            Self::StartpageDirectHtml => "Startpage (Web HTML)",
            Self::StartpageLiteSearch => "Startpage (Lite Endpoint)",
        }
    }

    /// Whether this step expects XML/RSS rather than HTML.
    pub const fn is_xml_rss(self) -> bool {
        matches!(self, Self::BingRssXml)
    }

    /// Whether this step expects JSON rather than HTML.
    pub const fn is_json(self) -> bool {
        matches!(self, Self::BraveSuggestApi | Self::GoogleCustomSearchApi)
    }
}

/// SafeSearch filtering level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SafeSearchLevel {
    /// No SafeSearch filtering.
    Off,
    /// Moderate/default SafeSearch filtering.
    #[default]
    Moderate,
    /// Strict SafeSearch filtering.
    Strict,
}

impl SafeSearchLevel {
    const fn google_param(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Moderate => "medium",
            Self::Strict => "active",
        }
    }

    const fn brave_param(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Moderate => "moderate",
            Self::Strict => "strict",
        }
    }

    const fn bing_param(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Moderate => "moderate",
            Self::Strict => "strict",
        }
    }

    const fn ddg_kp_param(self) -> &'static str {
        match self {
            Self::Off => "-2",
            Self::Moderate => "-1",
            Self::Strict => "1",
        }
    }

    const fn startpage_param(self) -> &'static str {
        match self {
            Self::Off => "0",
            Self::Moderate => "1",
            Self::Strict => "2",
        }
    }
}

/// Time-range filter for search queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeRangeFilter {
    /// No time restriction.
    #[default]
    Any,
    /// Past hour.
    PastHour,
    /// Past 24 hours.
    PastDay,
    /// Past 7 days.
    PastWeek,
    /// Past 30 days / month.
    PastMonth,
    /// Past 365 days / year.
    PastYear,
}

impl TimeRangeFilter {
    const fn google_tbs(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::PastHour => Some("qdr:h"),
            Self::PastDay => Some("qdr:d"),
            Self::PastWeek => Some("qdr:w"),
            Self::PastMonth => Some("qdr:m"),
            Self::PastYear => Some("qdr:y"),
        }
    }

    const fn brave_tf(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::PastHour | Self::PastDay => Some("pd"),
            Self::PastWeek => Some("pw"),
            Self::PastMonth => Some("pm"),
            Self::PastYear => Some("py"),
        }
    }

    const fn ddg_df(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::PastHour | Self::PastDay => Some("d"),
            Self::PastWeek => Some("w"),
            Self::PastMonth => Some("m"),
            Self::PastYear => Some("y"),
        }
    }

    const fn bing_filters(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::PastHour | Self::PastDay => Some("ex1:\"ez1\""),
            Self::PastWeek => Some("ex1:\"ez2\""),
            Self::PastMonth => Some("ex1:\"ez3\""),
            Self::PastYear => Some("ex1:\"ez5_19700_20100\""),
        }
    }

    const fn startpage_with_date(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::PastHour | Self::PastDay => Some("d"),
            Self::PastWeek => Some("w"),
            Self::PastMonth => Some("m"),
            Self::PastYear => Some("y"),
        }
    }
}

/// Geographic/market region preference for search results.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SearchRegion {
    #[default]
    Global,
    Us,
    Uk,
    India,
    Germany,
    France,
    Japan,
    Canada,
    Australia,
    Brazil,
    Spain,
    Italy,
    Netherlands,
    Singapore,
    Custom {
        country_code: String,
    },
}

impl SearchRegion {
    /// Two-letter ISO 3166-1 alpha-2 country code (uppercase), if region-specific.
    pub fn country_code(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Us => Some("US"),
            Self::Uk => Some("GB"),
            Self::India => Some("IN"),
            Self::Germany => Some("DE"),
            Self::France => Some("FR"),
            Self::Japan => Some("JP"),
            Self::Canada => Some("CA"),
            Self::Australia => Some("AU"),
            Self::Brazil => Some("BR"),
            Self::Spain => Some("ES"),
            Self::Italy => Some("IT"),
            Self::Netherlands => Some("NL"),
            Self::Singapore => Some("SG"),
            Self::Custom { country_code } => {
                if country_code.trim().is_empty() {
                    None
                } else {
                    Some(country_code.trim())
                }
            }
        }
    }

    /// DuckDuckGo `kl` region parameter (e.g., `"us-en"`, `"uk-en"`, `"in-en"`).
    pub fn ddg_kl(&self) -> String {
        match self {
            Self::Global => "wt-wt".to_string(),
            Self::Us => "us-en".to_string(),
            Self::Uk => "uk-en".to_string(),
            Self::India => "in-en".to_string(),
            Self::Germany => "de-de".to_string(),
            Self::France => "fr-fr".to_string(),
            Self::Japan => "jp-jp".to_string(),
            Self::Canada => "ca-en".to_string(),
            Self::Australia => "au-en".to_string(),
            Self::Brazil => "br-pt".to_string(),
            Self::Spain => "es-es".to_string(),
            Self::Italy => "it-it".to_string(),
            Self::Netherlands => "nl-nl".to_string(),
            Self::Singapore => "sg-en".to_string(),
            Self::Custom { country_code } => {
                let lower = country_code.trim().to_ascii_lowercase();
                if lower.len() == 2 {
                    format!("{lower}-en")
                } else {
                    "wt-wt".to_string()
                }
            }
        }
    }

    /// Google `gl` parameter (lowercase 2-letter country code).
    pub fn google_gl(&self) -> Option<String> {
        self.country_code().map(|c| c.to_ascii_lowercase())
    }

    /// Bing `cc` market parameter (uppercase 2-letter country code).
    pub fn bing_cc(&self) -> Option<String> {
        self.country_code().map(|c| c.to_ascii_uppercase())
    }
}

/// Complete search query parameters for building requests and dispatching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// Raw query string entered by the user.
    pub raw_query: String,
    /// Selected primary search provider.
    pub provider: SearchProvider,
    /// 1-based page number.
    pub page: u32,
    /// Target regional market.
    pub region: SearchRegion,
    /// Preferred BCP-47 language tag (e.g. `"en-US"`).
    pub language: String,
    /// SafeSearch level.
    pub safe_search: SafeSearchLevel,
    /// Recency filter.
    pub time_range: TimeRangeFilter,
    /// Whether to request verbatim/exact matching (when supported).
    pub verbatim: bool,
    /// Optional `site:` domain filter.
    pub site_filter: Option<String>,
    /// Optional `filetype:` filter.
    pub filetype_filter: Option<String>,
}

impl SearchQuery {
    /// Creates a new search query for `provider` with sensible mobile defaults.
    pub fn new(provider: SearchProvider, raw_query: impl Into<String>) -> Self {
        Self {
            raw_query: raw_query.into(),
            provider,
            page: 1,
            region: SearchRegion::Global,
            language: "en-US".to_string(),
            safe_search: SafeSearchLevel::Moderate,
            time_range: TimeRangeFilter::Any,
            verbatim: false,
            site_filter: None,
            filetype_filter: None,
        }
    }

    /// Sets the 1-based results page number (clamped to `>= 1`).
    pub fn with_page(mut self, page: u32) -> Self {
        self.page = page.max(1);
        self
    }

    /// Sets the regional market preference.
    pub fn with_region(mut self, region: SearchRegion) -> Self {
        self.region = region;
        self
    }

    /// Sets the preferred BCP-47 language tag.
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        let lang = language.into();
        if !lang.trim().is_empty() {
            self.language = lang;
        }
        self
    }

    /// Sets the SafeSearch filtering level.
    pub fn with_safe_search(mut self, safe_search: SafeSearchLevel) -> Self {
        self.safe_search = safe_search;
        self
    }

    /// Sets the time-range filter.
    pub fn with_time_range(mut self, time_range: TimeRangeFilter) -> Self {
        self.time_range = time_range;
        self
    }

    /// Enables or disables verbatim query mode.
    pub fn with_verbatim(mut self, verbatim: bool) -> Self {
        self.verbatim = verbatim;
        self
    }

    /// Constrains results to a domain via `site:`.
    pub fn with_site(mut self, site: impl Into<String>) -> Self {
        let s = site.into().trim().to_string();
        self.site_filter = if s.is_empty() { None } else { Some(s) };
        self
    }

    /// Constrains results to a file extension via `filetype:`.
    pub fn with_filetype(mut self, filetype: impl Into<String>) -> Self {
        let ft = filetype.into().trim().to_string();
        self.filetype_filter = if ft.is_empty() { None } else { Some(ft) };
        self
    }

    /// Produces the effective search string including any `site:` / `filetype:` modifiers.
    pub fn effective_query(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let trimmed = self.raw_query.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
        if let Some(ref site) = self.site_filter {
            let clean = site.trim();
            if !clean.is_empty() && !trimmed.contains("site:") {
                parts.push(format!("site:{clean}"));
            }
        }
        if let Some(ref ft) = self.filetype_filter {
            let clean = ft.trim().trim_start_matches('.');
            if !clean.is_empty() && !trimmed.contains("filetype:") {
                parts.push(format!("filetype:{clean}"));
            }
        }
        parts.join(" ")
    }

    /// Primary language subtag (e.g., `"en"` from `"en-US"`).
    pub fn primary_lang(&self) -> &str {
        self.language
            .split(['-', '_'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("en")
    }
}

/// Specific reason a search response was flagged as a bot wall or unusable shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WallReason {
    /// HTTP status indicates rate-limiting or access denial (403, 429, 503).
    HttpBlocked(u16),
    /// Google `/sorry/` or reCAPTCHA unusual-traffic block.
    GoogleSorryCaptcha,
    /// Google `enablejs` or JS-only empty shell.
    GoogleJsChallenge,
    /// Google EU/region consent interstitial without results.
    GoogleConsentWall,
    /// Cloudflare Turnstile / JS challenge / PoW challenge.
    CloudflareOrPowChallenge,
    /// Provider-specific CAPTCHA or anomaly modal (Bing, DDG, Ecosia, Startpage).
    ProviderCaptcha(String),
    /// Response body is empty or lacks any parseable SERP container.
    EmptyOrNoSerpShell,
}

impl fmt::Display for WallReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HttpBlocked(code) => write!(f, "HTTP {code} block"),
            Self::GoogleSorryCaptcha => f.write_str("Google unusual-traffic CAPTCHA wall"),
            Self::GoogleJsChallenge => f.write_str("Google JavaScript challenge shell"),
            Self::GoogleConsentWall => f.write_str("Google consent interstitial"),
            Self::CloudflareOrPowChallenge => f.write_str("Cloudflare/PoW anti-bot challenge"),
            Self::ProviderCaptcha(msg) => write!(f, "CAPTCHA wall: {msg}"),
            Self::EmptyOrNoSerpShell => f.write_str("Empty or non-SERP response shell"),
        }
    }
}

/// Errors produced by the search request builder, parser, or dispatcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchError {
    /// Query string was empty or whitespace-only.
    EmptyQuery,
    /// Built or parsed URL was invalid.
    InvalidUrl(String),
    /// Transport / network / TLS failure.
    Network(String),
    /// Server returned non-2xx HTTP status.
    HttpStatus {
        status: u16,
        provider: SearchProvider,
        url: String,
    },
    /// Response was detected as an anti-bot wall or JS challenge.
    BotWallDetected {
        provider: SearchProvider,
        reason: WallReason,
        url: String,
    },
    /// Response parsed cleanly but contained zero usable results or answers.
    EmptySerp {
        provider: SearchProvider,
        url: String,
    },
    /// Malformed payload (e.g., invalid JSON/XML).
    ParseError(String),
    /// Every step in the selected engine's own resolution chain failed.
    AllStepsExhausted {
        provider: SearchProvider,
        attempts: Vec<StepFailure>,
    },
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyQuery => f.write_str("search query cannot be empty"),
            Self::InvalidUrl(msg) => write!(f, "invalid URL: {msg}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::HttpStatus {
                status,
                provider,
                url,
            } => write!(f, "{provider} returned HTTP {status} for {url}"),
            Self::BotWallDetected {
                provider,
                reason,
                url,
            } => write!(f, "{provider} bot wall ({reason}) at {url}"),
            Self::EmptySerp { provider, url } => {
                write!(f, "{provider} returned zero parseable results from {url}")
            }
            Self::ParseError(msg) => write!(f, "parse error: {msg}"),
            Self::AllStepsExhausted { provider, attempts } => {
                write!(
                    f,
                    "all {} resolution steps failed for {}",
                    attempts.len(),
                    provider
                )
            }
        }
    }
}

impl std::error::Error for SearchError {}

/// Failure record for a single attempted resolution step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepFailure {
    /// The resolution step that was tried.
    pub step: SearchResolutionStep,
    /// Target URL requested.
    pub url: String,
    /// Concise failure description.
    pub reason: String,
}

/// Telemetry record for every step attempted by [`SearchDispatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepAttemptLog {
    /// Step attempted.
    pub step: SearchResolutionStep,
    /// Provider that actually served this step.
    pub serving_provider: SearchProvider,
    /// Requested URL.
    pub url: String,
    /// HTTP status code if a response was received.
    pub http_status: Option<u16>,
    /// Whether this step succeeded and produced usable SERP data.
    pub succeeded: bool,
    /// Diagnostic note or failure reason.
    pub detail: String,
}

// ============================================================================
// SECTION 2: URL PERCENT-CODEC, QUERY PARAMS, BASE64URL, AND HOST UTILITIES
// ============================================================================

/// Percent-encodes a string according to RFC 3986 unreserved characters.
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for &b in input.as_bytes() {
        if is_rfc3986_unreserved(b) {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0F));
        }
    }
    out
}

/// Percent-encodes a string using `application/x-www-form-urlencoded` (`+` for spaces).
pub fn url_encode_plus(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for &b in input.as_bytes() {
        if b == b' ' {
            out.push('+');
        } else if is_rfc3986_unreserved(b) {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0F));
        }
    }
    out
}

#[inline]
const fn is_rfc3986_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

#[inline]
const fn hex_upper(nibble: u8) -> char {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    DIGITS[(nibble & 0x0F) as usize] as char
}

#[inline]
const fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes a URI component (leaving `+` literal).
pub fn percent_decode(input: &str) -> String {
    percent_decode_internal(input, false)
}

/// Percent-decodes an `application/x-www-form-urlencoded` component (`+` becomes space).
pub fn percent_decode_plus(input: &str) -> String {
    percent_decode_internal(input, true)
}

fn percent_decode_internal(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut raw: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if plus_as_space && b == b'+' {
            raw.push(b' ');
            i += 1;
        } else if b == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2]))
        {
            raw.push((hi << 4) | lo);
            i += 3;
        } else {
            raw.push(b);
            i += 1;
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

/// Parses a URL query string (`a=1&b=two%20three`) into ordered decoded `(key, value)` pairs.
pub fn parse_query_params(query: &str) -> Vec<(String, String)> {
    let clean = query.strip_prefix('?').unwrap_or(query);
    let mut out = Vec::new();
    for pair in clean.split('&') {
        if pair.is_empty() {
            continue;
        }
        match pair.split_once('=') {
            Some((k, v)) => {
                out.push((percent_decode_plus(k), percent_decode_plus(v)));
            }
            None => {
                out.push((percent_decode_plus(pair), String::new()));
            }
        }
    }
    out
}

/// Extracts the first decoded value for `key` from a URL or raw query string.
pub fn extract_query_param(url_or_query: &str, key: &str) -> Option<String> {
    let q = match url_or_query.find('?') {
        Some(idx) => {
            let after_q = &url_or_query[idx + 1..];
            match after_q.find('#') {
                Some(h) => &after_q[..h],
                None => after_q,
            }
        }
        None => url_or_query,
    };
    let clean = q.strip_prefix('?').unwrap_or(q);
    for pair in clean.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((raw_k, raw_v)) = pair.split_once('=') {
            let decoded_k = percent_decode_plus(raw_k);
            if decoded_k == key {
                return Some(percent_decode_plus(raw_v));
            }
        }
    }
    None
}

/// Decodes a Base64URL string (RFC 4648 §5, tolerant of missing padding and standard `+`/`/`).
pub fn decode_base64_url(input: &str) -> Option<Vec<u8>> {
    let clean: String = input
        .trim()
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    if clean.is_empty() {
        return None;
    }
    let trimmed = clean.trim_end_matches('=');
    let mut out = Vec::with_capacity((trimmed.len() * 3) / 4 + 2);
    let mut acc: u32 = 0;
    let mut bits: u8 = 0;
    for b in trimmed.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// Validates that a URL is an `http://` or `https://` URL with a non-empty host.
pub fn is_safe_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || lower.starts_with("about:")
    {
        return false;
    }
    match Url::parse(trimmed) {
        Ok(parsed) => {
            matches!(parsed.scheme(), "http" | "https")
                && parsed.host().is_some_and(|h| !h.is_empty() && h.contains('.'))
        }
        Err(_) => false,
    }
}

/// Extracts a clean display breadcrumb (e.g., `"doc.rust-lang.org › book › ch01"`)
/// from a canonical HTTP(S) URL.
pub fn format_display_breadcrumb(url: &str) -> String {
    let Ok(parsed) = Url::parse(url.trim()) else {
        return url.trim().to_string();
    };
    let host = parsed.host().unwrap_or("");
    let clean_host = host.strip_prefix("www.").unwrap_or(host);
    let path = parsed.path().trim_matches('/');
    if path.is_empty() {
        return clean_host.to_string();
    }
    let mut segments: Vec<String> = Vec::new();
    for seg in path.split('/').take(3) {
        let decoded = percent_decode(seg);
        let compact = decoded.trim();
        if !compact.is_empty() {
            segments.push(truncate_with_ellipsis(compact, 28));
        }
    }
    if segments.is_empty() {
        clean_host.to_string()
    } else {
        format!("{clean_host} › {}", segments.join(" › "))
    }
}

/// Extracts the bare host without `www.` prefix for favicon/domain labels.
pub fn extract_favicon_host(url: &str) -> String {
    match Url::parse(url.trim()) {
        Ok(parsed) => {
            let h = parsed.host().unwrap_or("");
            h.strip_prefix("www.").unwrap_or(h).to_string()
        }
        Err(_) => String::new(),
    }
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, adding `...` if clipped.
pub fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

// ============================================================================
// SECTION 3: HTML5 ENTITY DECODING, WHITESPACE NORMALIZATION, AND ESCAPERS
// ============================================================================

/// Decodes HTML character references (named entities, decimal `&#N;`, hex `&#xH;`)
/// safely without panicking or emitting surrogates.
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((decoded, consumed)) = parse_html_entity(&input[i..])
        {
            out.push_str(&decoded);
            i += consumed;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_html_entity(slice: &str) -> Option<(String, usize)> {
    let rest = slice.strip_prefix('&')?;
    let semi_pos = rest.find(';').filter(|&p| p > 0 && p <= 32)?;
    let body = &rest[..semi_pos];
    let consumed = 1 + semi_pos + 1;

    if let Some(num_str) = body.strip_prefix('#') {
        let code = if let Some(hex) = num_str
            .strip_prefix('x')
            .or_else(|| num_str.strip_prefix('X'))
        {
            if hex.is_empty() {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if num_str.is_empty() {
                return None;
            }
            num_str.parse::<u32>().ok()?
        };
        let ch = html5_numeric_char(code);
        return Some((ch.to_string(), consumed));
    }

    named_html_entity(body).map(|s| (s.to_string(), consumed))
}

/// HTML5 numeric character reference mapping (including Windows-1252 C1 table 0x80..=0x9F).
fn html5_numeric_char(code: u32) -> char {
    match code {
        0x00 => '\u{FFFD}',
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0xD800..=0xDFFF | 0x11_0000..=u32::MAX => '\u{FFFD}',
        _ => char::from_u32(code).unwrap_or('\u{FFFD}'),
    }
}

/// Named HTML5 entity table covering XML core, punctuation, typography, math,
/// currency, arrows, and Latin-1 / Greek characters common in SERPs.
fn named_html_entity(name: &str) -> Option<&'static str> {
    match name {
        "amp" | "AMP" => Some("&"),
        "lt" | "LT" => Some("<"),
        "gt" | "GT" => Some(">"),
        "quot" | "QUOT" => Some("\""),
        "apos" => Some("'"),
        "nbsp" => Some(" "),
        "ensp" => Some(" "),
        "emsp" => Some(" "),
        "thinsp" => Some(" "),
        "zwnj" | "zwj" => Some(""),
        "iexcl" => Some("¡"),
        "cent" => Some("¢"),
        "pound" => Some("£"),
        "curren" => Some("¤"),
        "yen" => Some("¥"),
        "brvbar" => Some("¦"),
        "sect" => Some("§"),
        "uml" => Some("¨"),
        "copy" | "COPY" => Some("©"),
        "ordf" => Some("ª"),
        "laquo" => Some("«"),
        "not" => Some("¬"),
        "shy" => Some(""),
        "reg" | "REG" => Some("®"),
        "macr" => Some("¯"),
        "deg" => Some("°"),
        "plusmn" => Some("±"),
        "sup2" => Some("²"),
        "sup3" => Some("³"),
        "acute" => Some("´"),
        "micro" => Some("µ"),
        "para" => Some("¶"),
        "middot" => Some("·"),
        "cedil" => Some("¸"),
        "sup1" => Some("¹"),
        "ordm" => Some("º"),
        "raquo" => Some("»"),
        "frac14" => Some("¼"),
        "frac12" => Some("½"),
        "frac34" => Some("¾"),
        "iquest" => Some("¿"),
        "times" => Some("×"),
        "divide" => Some("÷"),
        "ndash" => Some("–"),
        "mdash" => Some("—"),
        "lsquo" => Some("‘"),
        "rsquo" => Some("’"),
        "sbquo" => Some("‚"),
        "ldquo" => Some("“"),
        "rdquo" => Some("”"),
        "bdquo" => Some("„"),
        "dagger" => Some("†"),
        "Dagger" => Some("‡"),
        "bull" => Some("•"),
        "hellip" => Some("…"),
        "permil" => Some("‰"),
        "prime" => Some("′"),
        "Prime" => Some("″"),
        "lsaquo" => Some("‹"),
        "rsaquo" => Some("›"),
        "oline" => Some("‾"),
        "frasl" => Some("⁄"),
        "euro" => Some("€"),
        "trade" | "TRADE" => Some("™"),
        "larr" => Some("←"),
        "uarr" => Some("↑"),
        "rarr" => Some("→"),
        "darr" => Some("↓"),
        "harr" => Some("↔"),
        "lArr" => Some("⇐"),
        "rArr" => Some("⇒"),
        "hArr" => Some("⇔"),
        "forall" => Some("∀"),
        "part" => Some("∂"),
        "exist" => Some("∃"),
        "empty" => Some("∅"),
        "nabla" => Some("∇"),
        "isin" => Some("∈"),
        "notin" => Some("∉"),
        "ni" => Some("∋"),
        "prod" => Some("∏"),
        "sum" => Some("∑"),
        "minus" => Some("−"),
        "lowast" => Some("∗"),
        "radic" => Some("√"),
        "prop" => Some("∝"),
        "infin" => Some("∞"),
        "ang" => Some("∠"),
        "and" => Some("∧"),
        "or" => Some("∨"),
        "cap" => Some("∩"),
        "cup" => Some("∪"),
        "int" => Some("∫"),
        "there4" => Some("∴"),
        "sim" => Some("∼"),
        "cong" => Some("≅"),
        "asymp" => Some("≈"),
        "ne" => Some("≠"),
        "equiv" => Some("≡"),
        "le" => Some("≤"),
        "ge" => Some("≥"),
        "sub" => Some("⊂"),
        "sup" => Some("⊃"),
        "nsub" => Some("⊄"),
        "sube" => Some("⊆"),
        "supe" => Some("⊇"),
        "oplus" => Some("⊕"),
        "otimes" => Some("⊗"),
        "perp" => Some("⊥"),
        "sdot" => Some("⋅"),
        "lceil" => Some("⌈"),
        "rceil" => Some("⌉"),
        "lfloor" => Some("⌊"),
        "rfloor" => Some("⌋"),
        "loz" => Some("◊"),
        "spades" => Some("♠"),
        "clubs" => Some("♣"),
        "hearts" => Some("♥"),
        "diams" => Some("♦"),
        "check" => Some("✓"),
        "cross" => Some("✗"),
        "starf" => Some("★"),
        "star" => Some("☆"),
        "Agrave" => Some("À"),
        "Aacute" => Some("Á"),
        "Acirc" => Some("Â"),
        "Atilde" => Some("Ã"),
        "Auml" => Some("Ä"),
        "Aring" => Some("Å"),
        "AElig" => Some("Æ"),
        "Ccedil" => Some("Ç"),
        "Egrave" => Some("È"),
        "Eacute" => Some("É"),
        "Ecirc" => Some("Ê"),
        "Euml" => Some("Ë"),
        "Igrave" => Some("Ì"),
        "Iacute" => Some("Í"),
        "Icirc" => Some("Î"),
        "Iuml" => Some("Ï"),
        "Ntilde" => Some("Ñ"),
        "Ograve" => Some("Ò"),
        "Oacute" => Some("Ó"),
        "Ocirc" => Some("Ô"),
        "Otilde" => Some("Õ"),
        "Ouml" => Some("Ö"),
        "Oslash" => Some("Ø"),
        "Ugrave" => Some("Ù"),
        "Uacute" => Some("Ú"),
        "Ucirc" => Some("Û"),
        "Uuml" => Some("Ü"),
        "Yacute" => Some("Ý"),
        "szlig" => Some("ß"),
        "agrave" => Some("à"),
        "aacute" => Some("á"),
        "acirc" => Some("â"),
        "atilde" => Some("ã"),
        "auml" => Some("ä"),
        "aring" => Some("å"),
        "aelig" => Some("æ"),
        "ccedil" => Some("ç"),
        "egrave" => Some("è"),
        "eacute" => Some("é"),
        "ecirc" => Some("ê"),
        "euml" => Some("ë"),
        "igrave" => Some("ì"),
        "iacute" => Some("í"),
        "icirc" => Some("î"),
        "iuml" => Some("ï"),
        "ntilde" => Some("ñ"),
        "ograve" => Some("ò"),
        "oacute" => Some("ó"),
        "ocirc" => Some("ô"),
        "otilde" => Some("õ"),
        "ouml" => Some("ö"),
        "oslash" => Some("ø"),
        "ugrave" => Some("ù"),
        "uacute" => Some("ú"),
        "ucirc" => Some("û"),
        "uuml" => Some("ü"),
        "yacute" => Some("ý"),
        "yuml" => Some("ÿ"),
        "OElig" => Some("Œ"),
        "oelig" => Some("œ"),
        "Scaron" => Some("Š"),
        "scaron" => Some("š"),
        "Yuml" => Some("Ÿ"),
        "circ" => Some("ˆ"),
        "tilde" => Some("˜"),
        "Alpha" => Some("Α"),
        "Beta" => Some("Β"),
        "Gamma" => Some("Γ"),
        "Delta" => Some("Δ"),
        "Epsilon" => Some("Ε"),
        "Zeta" => Some("Ζ"),
        "Eta" => Some("Η"),
        "Theta" => Some("Θ"),
        "Iota" => Some("Ι"),
        "Kappa" => Some("Κ"),
        "Lambda" => Some("Λ"),
        "Mu" => Some("Μ"),
        "Nu" => Some("Ν"),
        "Xi" => Some("Ξ"),
        "Omicron" => Some("Ο"),
        "Pi" => Some("Π"),
        "Rho" => Some("Ρ"),
        "Sigma" => Some("Σ"),
        "Tau" => Some("Τ"),
        "Upsilon" => Some("Υ"),
        "Phi" => Some("Φ"),
        "Chi" => Some("Χ"),
        "Psi" => Some("Ψ"),
        "Omega" => Some("Ω"),
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" => Some("θ"),
        "iota" => Some("ι"),
        "kappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "omicron" => Some("ο"),
        "pi" => Some("π"),
        "rho" => Some("ρ"),
        "sigmaf" => Some("ς"),
        "sigma" => Some("σ"),
        "tau" => Some("τ"),
        "upsilon" => Some("υ"),
        "phi" => Some("φ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),
        _ => None,
    }
}

/// Collapses runs of ASCII/Unicode whitespace into single spaces and trims ends.
pub fn normalize_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_space = true;
    for ch in input.chars() {
        if ch.is_whitespace() || ch == '\u{00A0}' {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(ch);
            in_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Strips inline HTML tags from a fragment (for RSS/JSON snippets) and decodes entities.
pub fn strip_html_tags(input: &str) -> String {
    let mut plain = String::with_capacity(input.len());
    let mut in_tag = false;
    let mut quote: Option<char> = None;
    let mut tag_buf = String::new();
    for ch in input.chars() {
        if in_tag {
            if let Some(q) = quote {
                if ch == q {
                    quote = None;
                }
            } else if ch == '"' || ch == '\'' {
                quote = Some(ch);
            } else if ch == '>' {
                in_tag = false;
                let tag_name = tag_buf
                    .trim_start_matches('/')
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if is_block_spacing_tag(&tag_name) && !plain.ends_with(' ') && !plain.is_empty() {
                    plain.push(' ');
                }
                tag_buf.clear();
            } else if tag_buf.len() < 32 {
                tag_buf.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else {
            plain.push(ch);
        }
    }
    normalize_whitespace(&decode_html_entities(&plain))
}

/// Escapes text safely for HTML element body content.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes text safely for double-quoted HTML attributes (`href="..."`, `value="..."`).
pub fn escape_html_attr(input: &str) -> String {
    escape_html(input)
}

// ============================================================================
// SECTION 4: PURE-RUST JSON PARSER & EMBEDDED HYDRATION EXTRACTOR
// ============================================================================

const MAX_JSON_DEPTH: usize = 64;

/// Pure-Rust JSON value tree used for structured SERP widgets (`ld+json`, Brave
/// hydration/suggest JSON, Ecosia `__NEXT_DATA__`, and DuckDuckGo instant widgets).
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// Looks up a field in a JSON object (preserving first match).
    pub fn get(&self, key: &str) -> Option<&Self> {
        if let Self::Object(entries) = self {
            entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }

    /// Indexes into a JSON array.
    pub fn index(&self, idx: usize) -> Option<&Self> {
        if let Self::Array(items) = self {
            items.get(idx)
        } else {
            None
        }
    }

    /// Returns string slice if `Self::String`.
    pub fn as_str(&self) -> Option<&str> {
        if let Self::String(s) = self {
            Some(s.as_str())
        } else {
            None
        }
    }

    /// Returns array slice if `Self::Array`.
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        if let Self::Array(arr) = self {
            Some(arr.as_slice())
        } else {
            None
        }
    }

    /// Returns object entries if `Self::Object`.
    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        if let Self::Object(entries) = self {
            Some(entries.as_slice())
        } else {
            None
        }
    }

    /// Returns numeric value if `Self::Number`.
    pub fn as_f64(&self) -> Option<f64> {
        if let Self::Number(n) = self {
            Some(*n)
        } else {
            None
        }
    }

    /// Returns boolean value if `Self::Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        if let Self::Bool(b) = self {
            Some(*b)
        } else {
            None
        }
    }
}

/// Parses a JSON document or fragment with strict recursion limits.
pub fn parse_json(input: &str) -> Result<JsonValue, SearchError> {
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return Err(SearchError::ParseError(format!(
            "trailing JSON characters at byte {}",
            parser.pos
        )));
    }
    Ok(val)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, SearchError> {
        if depth > MAX_JSON_DEPTH {
            return Err(SearchError::ParseError("JSON nesting depth exceeded".into()));
        }
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err(SearchError::ParseError("unexpected end of JSON".into()));
        };
        match b {
            b'n' => self.parse_literal(b"null", JsonValue::Null),
            b't' => self.parse_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonValue::Bool(false)),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(SearchError::ParseError(format!(
                "unexpected JSON byte 0x{other:02X} at {}",
                self.pos
            ))),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, SearchError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(SearchError::ParseError(format!(
                "invalid JSON literal at byte {}",
                self.pos
            )))
        }
    }

    fn parse_string(&mut self) -> Result<String, SearchError> {
        if self.peek() != Some(b'"') {
            return Err(SearchError::ParseError("expected '\"'".into()));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(esc) = self.peek() else {
                    return Err(SearchError::ParseError("unterminated string escape".into()));
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.read_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.read_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let combined = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else {
                            out.push(char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return Err(SearchError::ParseError("invalid JSON escape".into())),
                }
            } else if b < 0x20 {
                return Err(SearchError::ParseError(
                    "unescaped control character in JSON string".into(),
                ));
            } else if b < 0x80 {
                out.push(char::from(b));
                self.pos += 1;
            } else {
                let s = std::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| SearchError::ParseError("invalid UTF-8 in JSON".into()))?;
                let ch = s
                    .chars()
                    .next()
                    .ok_or_else(|| SearchError::ParseError("unexpected EOF".into()))?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(SearchError::ParseError("unterminated JSON string".into()))
    }

    fn read_hex4(&mut self) -> Result<u16, SearchError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(SearchError::ParseError("truncated \\uXXXX escape".into()));
        }
        let mut val: u16 = 0;
        for i in 0..4 {
            let d = from_hex(self.bytes[self.pos + i])
                .ok_or_else(|| SearchError::ParseError("invalid hex digit in \\uXXXX".into()))?;
            val = (val << 4) | u16::from(d);
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<JsonValue, SearchError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.peek() == Some(b'0') {
            self.pos += 1;
        } else {
            let mut digits = 0;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
                digits += 1;
            }
            if digits == 0 {
                return Err(SearchError::ParseError("invalid JSON number".into()));
            }
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let mut frac = 0;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
                frac += 1;
            }
            if frac == 0 {
                return Err(SearchError::ParseError("invalid JSON fraction".into()));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let mut exp = 0;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
                exp += 1;
            }
            if exp == 0 {
                return Err(SearchError::ParseError("invalid JSON exponent".into()));
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| SearchError::ParseError("invalid UTF-8 in number".into()))?;
        let n = slice
            .parse::<f64>()
            .map_err(|_| SearchError::ParseError("float parse error".into()))?;
        Ok(JsonValue::Number(n))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, SearchError> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(SearchError::ParseError("expected ',' or ']' in array".into())),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, SearchError> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(SearchError::ParseError("expected ':' in JSON object".into()));
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(SearchError::ParseError("expected ',' or '}' in object".into())),
            }
        }
    }
}

/// Scans script/JS text for a balanced JSON object or array starting at the first
/// `{` or `[` after `marker` and parses it.
pub fn extract_json_after_marker(script_text: &str, marker: &str) -> Option<JsonValue> {
    let idx = script_text.find(marker)?;
    let tail = &script_text[idx + marker.len()..];
    let start_offset = tail.find(['{', '['])?;
    let json_slice = extract_balanced_json_slice(&tail[start_offset..])?;
    parse_json(json_slice).ok()
}

fn extract_balanced_json_slice(input: &str) -> Option<&str> {
    let bytes = input.as_bytes();
    let first = *bytes.first()?;
    if first != b'{' && first != b'[' {
        return None;
    }
    let mut stack: Vec<u8> = Vec::with_capacity(32);
    let mut in_string = false;
    let mut escape = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_string {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => {
                let expected = stack.pop()?;
                if b != expected {
                    return None;
                }
                if stack.is_empty() {
                    return Some(&input[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

// ============================================================================
// SECTION 5: RESILIENT HTML5-TOLERANT DOM-LITE PARSER & CSS SELECTOR ENGINE
// ============================================================================

const MAX_HTML_NODES: usize = 120_000;
const MAX_HTML_DEPTH: usize = 256;

/// Kind of node in [`HtmlDocument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlNodeKind {
    /// Root document container.
    Document,
    /// An HTML element with lowercase tag name and attribute list.
    Element {
        tag: String,
        attrs: Vec<(String, String)>,
    },
    /// Decoded text node.
    Text(String),
    /// HTML comment node.
    Comment(String),
}

/// Arena-allocated node inside [`HtmlDocument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlNode {
    /// Node index within `HtmlDocument::nodes`.
    pub id: usize,
    /// Parent node index (`None` for the root `Document` node).
    pub parent: Option<usize>,
    /// Ordered child node indices.
    pub children: Vec<usize>,
    /// Payload for this node.
    pub kind: HtmlNodeKind,
}

impl HtmlNode {
    /// Lowercase tag name if this node is an element.
    pub fn tag_name(&self) -> Option<&str> {
        if let HtmlNodeKind::Element { tag, .. } = &self.kind {
            Some(tag.as_str())
        } else {
            None
        }
    }

    /// Attribute value (case-insensitive lookup) if this node is an element.
    pub fn attr(&self, name: &str) -> Option<&str> {
        if let HtmlNodeKind::Element { attrs, .. } = &self.kind {
            let lower = name.to_ascii_lowercase();
            attrs
                .iter()
                .find(|(k, _)| k == &lower)
                .map(|(_, v)| v.as_str())
        } else {
            None
        }
    }

    /// Returns `true` if this element has a given attribute (even if empty).
    pub fn has_attr(&self, name: &str) -> bool {
        self.attr(name).is_some()
    }

    /// Returns the element's `id` attribute, if present.
    pub fn element_id(&self) -> Option<&str> {
        self.attr("id")
    }

    /// Returns `true` if `class` attribute contains `target_class` as a whitespace-separated token.
    pub fn has_class(&self, target_class: &str) -> bool {
        self.attr("class").is_some_and(|cls| {
            cls.split_ascii_whitespace()
                .any(|token| token == target_class)
        })
    }
}

/// Arena-based, panic-free, HTML5-tolerant DOM tree for SERP extraction.
#[derive(Debug, Clone)]
pub struct HtmlDocument {
    nodes: Vec<HtmlNode>,
    truncated: bool,
}

impl HtmlDocument {
    /// Parses raw HTML (even deeply broken or truncated HTML) into a queryable tree.
    pub fn parse(html: &str) -> Self {
        let mut builder = HtmlTreeBuilder {
            nodes: vec![HtmlNode {
                id: 0,
                parent: None,
                children: Vec::new(),
                kind: HtmlNodeKind::Document,
            }],
            open_stack: vec![0],
            truncated: false,
        };
        builder.parse_str(html);
        Self {
            nodes: builder.nodes,
            truncated: builder.truncated,
        }
    }

    /// Total number of nodes parsed.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if parsing hit [`MAX_HTML_NODES`] safety cap.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Retrieves a node by index.
    pub fn node(&self, id: usize) -> Option<&HtmlNode> {
        self.nodes.get(id)
    }

    /// Returns the `<title>` inner text, if present.
    pub fn title_text(&self) -> Option<String> {
        let tid = self.select_first("title")?;
        let text = normalize_whitespace(&self.inner_text(tid));
        if text.is_empty() { None } else { Some(text) }
    }

    /// Returns normalized visible inner text of `node_id` (skipping `<script>`, `<style>`, `<noscript>`).
    pub fn inner_text(&self, node_id: usize) -> String {
        let mut buf = String::new();
        self.collect_text_recursive(node_id, &mut buf, false);
        normalize_whitespace(&buf)
    }

    /// Returns raw inner text including `<script>` / `<style>` content (useful for script extraction).
    pub fn raw_text(&self, node_id: usize) -> String {
        let mut buf = String::new();
        self.collect_text_recursive(node_id, &mut buf, true);
        buf
    }

    /// Returns inner text while skipping any descendant matching `excluded_selector`.
    pub fn inner_text_excluding(&self, node_id: usize, excluded_selector: &str) -> String {
        let excluded: HashSet<usize> = if let Ok(sel) = CssSelectorList::parse(excluded_selector) {
            self.nodes
                .iter()
                .filter(|n| matches!(n.kind, HtmlNodeKind::Element { .. }) && sel.matches(self, n.id))
                .map(|n| n.id)
                .collect()
        } else {
            HashSet::new()
        };
        let mut buf = String::new();
        self.collect_text_excluding_recursive(node_id, &excluded, &mut buf);
        normalize_whitespace(&buf)
    }

    fn collect_text_recursive(&self, node_id: usize, out: &mut String, include_raw_tags: bool) {
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        match &node.kind {
            HtmlNodeKind::Text(t) => {
                out.push_str(t);
            }
            HtmlNodeKind::Element { tag, .. } => {
                if !include_raw_tags && matches!(tag.as_str(), "script" | "style" | "noscript" | "template") {
                    return;
                }
                let block_break = is_block_spacing_tag(tag);
                if block_break && !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
                for &child in &node.children {
                    self.collect_text_recursive(child, out, include_raw_tags);
                }
                if block_break && !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            HtmlNodeKind::Document => {
                for &child in &node.children {
                    self.collect_text_recursive(child, out, include_raw_tags);
                }
            }
            HtmlNodeKind::Comment(_) => {}
        }
    }

    fn collect_text_excluding_recursive(
        &self,
        node_id: usize,
        excluded: &HashSet<usize>,
        out: &mut String,
    ) {
        if excluded.contains(&node_id) {
            return;
        }
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        match &node.kind {
            HtmlNodeKind::Text(t) => out.push_str(t),
            HtmlNodeKind::Element { tag, .. } => {
                if matches!(tag.as_str(), "script" | "style" | "noscript" | "template") {
                    return;
                }
                let block_break = is_block_spacing_tag(tag);
                if block_break && !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
                for &child in &node.children {
                    self.collect_text_excluding_recursive(child, excluded, out);
                }
                if block_break && !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            HtmlNodeKind::Document => {
                for &child in &node.children {
                    self.collect_text_excluding_recursive(child, excluded, out);
                }
            }
            HtmlNodeKind::Comment(_) => {}
        }
    }

    /// Queries all element node IDs in document order matching `selector`.
    pub fn select(&self, selector: &str) -> Vec<usize> {
        let Ok(list) = CssSelectorList::parse(selector) else {
            return Vec::new();
        };
        let mut results = Vec::new();
        for node in &self.nodes {
            if matches!(node.kind, HtmlNodeKind::Element { .. }) && list.matches(self, node.id) {
                results.push(node.id);
            }
        }
        results
    }

    /// Queries all descendant element IDs under `scope_id` matching `selector`.
    pub fn select_within(&self, scope_id: usize, selector: &str) -> Vec<usize> {
        let Ok(list) = CssSelectorList::parse(selector) else {
            return Vec::new();
        };
        let mut results = Vec::new();
        self.collect_within(scope_id, &list, &mut results);
        results
    }

    /// Queries the first descendant element ID under `scope_id` matching `selector`.
    pub fn select_first_within(&self, scope_id: usize, selector: &str) -> Option<usize> {
        let list = CssSelectorList::parse(selector).ok()?;
        self.find_first_within(scope_id, &list)
    }

    /// Queries the first element ID in document order matching `selector`.
    pub fn select_first(&self, selector: &str) -> Option<usize> {
        let list = CssSelectorList::parse(selector).ok()?;
        for node in &self.nodes {
            if matches!(node.kind, HtmlNodeKind::Element { .. }) && list.matches(self, node.id) {
                return Some(node.id);
            }
        }
        None
    }

    fn collect_within(&self, node_id: usize, list: &CssSelectorList, out: &mut Vec<usize>) {
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        for &child in &node.children {
            if let Some(cnode) = self.nodes.get(child)
                && matches!(cnode.kind, HtmlNodeKind::Element { .. })
            {
                if list.matches(self, child) {
                    out.push(child);
                }
                self.collect_within(child, list, out);
            }
        }
    }

    fn find_first_within(&self, node_id: usize, list: &CssSelectorList) -> Option<usize> {
        let node = self.nodes.get(node_id)?;
        for &child in &node.children {
            if let Some(cnode) = self.nodes.get(child)
                && matches!(cnode.kind, HtmlNodeKind::Element { .. })
            {
                if list.matches(self, child) {
                    return Some(child);
                }
                if let Some(found) = self.find_first_within(child, list) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Returns direct element children of `node_id`.
    pub fn child_elements(&self, node_id: usize) -> Vec<usize> {
        let Some(node) = self.nodes.get(node_id) else {
            return Vec::new();
        };
        node.children
            .iter()
            .copied()
            .filter(|&cid| {
                self.nodes
                    .get(cid)
                    .is_some_and(|n| matches!(n.kind, HtmlNodeKind::Element { .. }))
            })
            .collect()
    }

    /// Returns `true` if `node_id` has an ancestor matching `tag_name`.
    pub fn has_ancestor_tag(&self, node_id: usize, tag_name: &str) -> bool {
        let mut cur = self.nodes.get(node_id).and_then(|n| n.parent);
        while let Some(pid) = cur {
            let Some(p) = self.nodes.get(pid) else {
                break;
            };
            if p.tag_name() == Some(tag_name) {
                return true;
            }
            cur = p.parent;
        }
        false
    }

    /// Checks whether `node_id` or any ancestor matches `selector`.
    pub fn closest(&self, node_id: usize, selector: &str) -> Option<usize> {
        let list = CssSelectorList::parse(selector).ok()?;
        let mut cur = Some(node_id);
        while let Some(id) = cur {
            let node = self.nodes.get(id)?;
            if matches!(node.kind, HtmlNodeKind::Element { .. }) && list.matches(self, id) {
                return Some(id);
            }
            cur = node.parent;
        }
        None
    }

    /// Checks if any `<script>` element contains text matching `needle`.
    pub fn any_script_contains(&self, needle: &str) -> bool {
        for node in &self.nodes {
            if node.tag_name() == Some("script") {
                let raw = self.raw_text(node.id);
                if raw.contains(needle) {
                    return true;
                }
            }
        }
        false
    }

    /// Returns all `<script>` inner texts in document order.
    pub fn script_texts(&self) -> Vec<String> {
        let mut out = Vec::new();
        for node in &self.nodes {
            if node.tag_name() == Some("script") {
                let raw = self.raw_text(node.id);
                if !raw.trim().is_empty() {
                    out.push(raw);
                }
            }
        }
        out
    }
}

fn is_block_spacing_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "br"
            | "hr"
            | "li"
            | "tr"
            | "td"
            | "th"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "blockquote"
            | "dd"
            | "dt"
            | "cite"
    )
}

fn is_void_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_raw_text_html_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "textarea" | "title" | "noscript")
}

struct HtmlTreeBuilder {
    nodes: Vec<HtmlNode>,
    open_stack: Vec<usize>,
    truncated: bool,
}

impl HtmlTreeBuilder {
    fn current_parent(&self) -> usize {
        *self.open_stack.last().unwrap_or(&0)
    }

    fn push_node(&mut self, kind: HtmlNodeKind) -> Option<usize> {
        if self.nodes.len() >= MAX_HTML_NODES {
            self.truncated = true;
            return None;
        }
        let id = self.nodes.len();
        let parent = self.current_parent();
        self.nodes.push(HtmlNode {
            id,
            parent: Some(parent),
            children: Vec::new(),
            kind,
        });
        if let Some(p) = self.nodes.get_mut(parent) {
            p.children.push(id);
        }
        Some(id)
    }

    fn push_text(&mut self, raw: &str, decode: bool) {
        if raw.is_empty() {
            return;
        }
        let text = if decode {
            decode_html_entities(raw)
        } else {
            raw.to_string()
        };
        if text.is_empty() {
            return;
        }
        let parent = self.current_parent();
        if let Some(last_child_id) = self.nodes.get(parent).and_then(|p| p.children.last().copied())
            && let Some(HtmlNode {
                kind: HtmlNodeKind::Text(existing),
                ..
            }) = self.nodes.get_mut(last_child_id)
        {
            existing.push_str(&text);
            return;
        }
        self.push_node(HtmlNodeKind::Text(text));
    }

    fn implicit_close_for_open(&mut self, new_tag: &str) {
        let close_set: &[&str] = match new_tag {
            "li" => &["li"],
            "dt" | "dd" => &["dt", "dd"],
            "p" => &["p"],
            "option" => &["option"],
            "optgroup" => &["option", "optgroup"],
            "tr" => &["td", "th", "tr"],
            "td" | "th" => &["td", "th"],
            "thead" | "tbody" | "tfoot" => &["td", "th", "tr", "thead", "tbody", "tfoot"],
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => &["p"],
            "div" | "section" | "article" | "ul" | "ol" | "table" | "blockquote" | "header"
            | "footer" => &["p"],
            _ => return,
        };
        while self.open_stack.len() > 1 {
            let top = *self.open_stack.last().unwrap_or(&0);
            let Some(top_tag) = self.nodes.get(top).and_then(|n| n.tag_name()) else {
                break;
            };
            if close_set.contains(&top_tag) {
                self.open_stack.pop();
            } else {
                break;
            }
        }
    }

    fn close_tag(&mut self, tag: &str) {
        let search_limit = self.open_stack.len().saturating_sub(24);
        for idx in (1.max(search_limit)..self.open_stack.len()).rev() {
            let nid = self.open_stack[idx];
            if self.nodes.get(nid).and_then(|n| n.tag_name()) == Some(tag) {
                self.open_stack.truncate(idx);
                return;
            }
        }
    }

    fn parse_str(&mut self, html: &str) {
        let bytes = html.as_bytes();
        let len = bytes.len();
        let mut pos = 0;

        while pos < len && !self.truncated {
            let Some(rel_lt) = html[pos..].find('<') else {
                self.push_text(&html[pos..], true);
                break;
            };
            if rel_lt > 0 {
                self.push_text(&html[pos..pos + rel_lt], true);
            }
            pos += rel_lt;
            if pos + 1 >= len {
                self.push_text("<", false);
                break;
            }

            let next = bytes[pos + 1];
            if next == b'!' {
                if html[pos..].starts_with("<!--") {
                    let after_open = pos + 4;
                    if let Some(rel_end) = html[after_open..].find("-->") {
                        self.push_node(HtmlNodeKind::Comment(
                            html[after_open..after_open + rel_end].to_string(),
                        ));
                        pos = after_open + rel_end + 3;
                    } else {
                        self.push_node(HtmlNodeKind::Comment(html[after_open..].to_string()));
                        break;
                    }
                } else if html[pos..].len() >= 9
                    && html[pos..pos + 9].eq_ignore_ascii_case("<![CDATA[")
                {
                    let after_open = pos + 9;
                    if let Some(rel_end) = html[after_open..].find("]]>") {
                        self.push_text(&html[after_open..after_open + rel_end], false);
                        pos = after_open + rel_end + 3;
                    } else {
                        self.push_text(&html[after_open..], false);
                        break;
                    }
                } else {
                    // DOCTYPE or bogus declaration
                    if let Some(rel_gt) = html[pos..].find('>') {
                        pos += rel_gt + 1;
                    } else {
                        break;
                    }
                }
                continue;
            }

            if next == b'?' {
                if let Some(rel_gt) = html[pos..].find('>') {
                    pos += rel_gt + 1;
                } else {
                    break;
                }
                continue;
            }

            if next == b'/' {
                let name_start = pos + 2;
                let mut name_end = name_start;
                while name_end < len && is_tag_name_byte(bytes[name_end]) {
                    name_end += 1;
                }
                let close_name = html[name_start..name_end].to_ascii_lowercase();
                if let Some(rel_gt) = html[pos..].find('>') {
                    pos += rel_gt + 1;
                } else {
                    pos = len;
                }
                if !close_name.is_empty() {
                    self.close_tag(&close_name);
                }
                continue;
            }

            if !next.is_ascii_alphabetic() {
                self.push_text("<", false);
                pos += 1;
                continue;
            }

            // Start tag
            let name_start = pos + 1;
            let mut name_end = name_start;
            while name_end < len && is_tag_name_byte(bytes[name_end]) {
                name_end += 1;
            }
            let tag = html[name_start..name_end].to_ascii_lowercase();
            let (attrs, self_closing, after_tag) = parse_html_attributes(html, name_end);
            pos = after_tag;

            self.implicit_close_for_open(&tag);

            let is_void = is_void_html_tag(&tag) || self_closing;
            let raw_text_tag = !self_closing && is_raw_text_html_tag(&tag);

            if let Some(node_id) = self.push_node(HtmlNodeKind::Element {
                tag: tag.clone(),
                attrs,
            }) {
                if raw_text_tag {
                    let close_needle = format!("</{tag}");
                    let mut scan = pos;
                    let mut raw_end = len;
                    let mut next_pos = len;
                    while let Some(found) = find_ascii_case_insensitive(&html[scan..], &close_needle)
                    {
                        let candidate = scan + found;
                        let after_name = candidate + close_needle.len();
                        let valid_boundary = bytes.get(after_name).is_none_or(|&b| {
                            b == b'>' || b.is_ascii_whitespace() || b == b'/'
                        });
                        if valid_boundary {
                            raw_end = candidate;
                            if let Some(gt_rel) = html[after_name..].find('>') {
                                next_pos = after_name + gt_rel + 1;
                            } else {
                                next_pos = len;
                            }
                            break;
                        }
                        scan = after_name;
                    }
                    let raw_body = &html[pos..raw_end];
                    if !raw_body.is_empty() {
                        let decode = tag == "title" || tag == "textarea";
                        let saved_stack_len = self.open_stack.len();
                        self.open_stack.push(node_id);
                        self.push_text(raw_body, decode);
                        self.open_stack.truncate(saved_stack_len);
                    }
                    pos = next_pos;
                } else if !is_void && self.open_stack.len() < MAX_HTML_DEPTH {
                    self.open_stack.push(node_id);
                }
            }
        }
    }
}

#[inline]
fn is_tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':')
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() {
        return Some(0);
    }
    if hb.len() < nb.len() {
        return None;
    }
    for i in 0..=(hb.len() - nb.len()) {
        if hb[i..i + nb.len()]
            .iter()
            .zip(nb.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
    }
    None
}

fn parse_html_attributes(html: &str, start: usize) -> (Vec<(String, String)>, bool, usize) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = start;
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut self_closing = false;

    while pos < len {
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len {
            break;
        }
        if bytes[pos] == b'>' {
            pos += 1;
            break;
        }
        if bytes[pos] == b'/' {
            if pos + 1 < len && bytes[pos + 1] == b'>' {
                self_closing = true;
                pos += 2;
                break;
            }
            pos += 1;
            continue;
        }
        let name_start = pos;
        while pos < len
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        if pos == name_start {
            pos += 1;
            continue;
        }
        let name = html[name_start..pos].to_ascii_lowercase();

        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let value = if pos < len && bytes[pos] == b'=' {
            pos += 1;
            while pos < len && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < len && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                let quote = bytes[pos];
                pos += 1;
                let val_start = pos;
                while pos < len && bytes[pos] != quote {
                    pos += 1;
                }
                let raw_val = &html[val_start..pos];
                if pos < len && bytes[pos] == quote {
                    pos += 1;
                }
                decode_html_entities(raw_val)
            } else {
                let val_start = pos;
                while pos < len && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
                    pos += 1;
                }
                decode_html_entities(&html[val_start..pos])
            }
        } else {
            String::new()
        };

        if !attrs.iter().any(|(existing, _)| existing == &name) {
            attrs.push((name, value));
        }
    }

    (attrs, self_closing, pos)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrOp {
    Exists,
    Exact,
    StartsWith,
    EndsWith,
    Contains,
    WhitespaceWord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttrPredicate {
    name: String,
    op: AttrOp,
    value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CompoundSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrPredicate>,
}

impl CompoundSelector {
    fn matches_node(&self, node: &HtmlNode) -> bool {
        let HtmlNodeKind::Element { tag, .. } = &node.kind else {
            return false;
        };
        if let Some(ref t) = self.tag
            && t != "*"
            && t != tag
        {
            return false;
        }
        if let Some(ref id) = self.id
            && node.element_id() != Some(id.as_str())
        {
            return false;
        }
        for cls in &self.classes {
            if !node.has_class(cls) {
                return false;
            }
        }
        for pred in &self.attrs {
            let Some(actual) = node.attr(&pred.name) else {
                return false;
            };
            let ok = match pred.op {
                AttrOp::Exists => true,
                AttrOp::Exact => actual == pred.value,
                AttrOp::StartsWith => !pred.value.is_empty() && actual.starts_with(&pred.value),
                AttrOp::EndsWith => !pred.value.is_empty() && actual.ends_with(&pred.value),
                AttrOp::Contains => !pred.value.is_empty() && actual.contains(&pred.value),
                AttrOp::WhitespaceWord => {
                    !pred.value.is_empty()
                        && actual.split_ascii_whitespace().any(|w| w == pred.value)
                }
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Debug, Clone)]
struct ComplexSelector {
    head: CompoundSelector,
    rest: Vec<(Combinator, CompoundSelector)>,
}

impl ComplexSelector {
    fn matches(&self, doc: &HtmlDocument, node_id: usize) -> bool {
        if self.rest.is_empty() {
            return doc
                .node(node_id)
                .is_some_and(|n| self.head.matches_node(n));
        }
        let mut chain: Vec<&CompoundSelector> = Vec::with_capacity(self.rest.len() + 1);
        chain.push(&self.head);
        for (_, comp) in &self.rest {
            chain.push(comp);
        }
        let Some(last) = chain.last() else {
            return false;
        };
        if !doc.node(node_id).is_some_and(|n| last.matches_node(n)) {
            return false;
        }
        self.match_backwards(doc, node_id, self.rest.len())
    }

    fn match_backwards(&self, doc: &HtmlDocument, current_id: usize, idx: usize) -> bool {
        if idx == 0 {
            return true;
        }
        let (comb, _) = &self.rest[idx - 1];
        let target_comp = if idx == 1 {
            &self.head
        } else {
            &self.rest[idx - 2].1
        };
        let Some(current) = doc.node(current_id) else {
            return false;
        };
        match comb {
            Combinator::Child => {
                let Some(parent_id) = current.parent else {
                    return false;
                };
                doc.node(parent_id)
                    .is_some_and(|p| target_comp.matches_node(p))
                    && self.match_backwards(doc, parent_id, idx - 1)
            }
            Combinator::Descendant => {
                let mut anc = current.parent;
                while let Some(anc_id) = anc {
                    let Some(anc_node) = doc.node(anc_id) else {
                        break;
                    };
                    if target_comp.matches_node(anc_node)
                        && self.match_backwards(doc, anc_id, idx - 1)
                    {
                        return true;
                    }
                    anc = anc_node.parent;
                }
                false
            }
        }
    }
}

struct CssSelectorList {
    selectors: Vec<ComplexSelector>,
}

impl CssSelectorList {
    fn parse(input: &str) -> Result<Self, ()> {
        let mut selectors = Vec::new();
        for part in split_top_level_commas(input) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            selectors.push(parse_complex_selector(trimmed)?);
        }
        if selectors.is_empty() {
            return Err(());
        }
        Ok(Self { selectors })
    }

    fn matches(&self, doc: &HtmlDocument, node_id: usize) -> bool {
        self.selectors.iter().any(|s| s.matches(doc, node_id))
    }
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut bracket_depth: usize = 0;
    let mut quote: Option<u8> = None;
    let bytes = input.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b',' if bracket_depth == 0 => {
                parts.push(&input[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn parse_complex_selector(input: &str) -> Result<ComplexSelector, ()> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut pos = 0;

    let head = parse_compound_selector(input, &mut pos)?;
    let mut rest = Vec::new();

    while pos < len {
        let mut had_space = false;
        while pos < len && bytes[pos].is_ascii_whitespace() {
            had_space = true;
            pos += 1;
        }
        if pos >= len {
            break;
        }
        let comb = if bytes[pos] == b'>' {
            pos += 1;
            while pos < len && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            Combinator::Child
        } else if had_space {
            Combinator::Descendant
        } else {
            return Err(());
        };
        let comp = parse_compound_selector(input, &mut pos)?;
        rest.push((comb, comp));
    }

    Ok(ComplexSelector { head, rest })
}

fn parse_compound_selector(input: &str, pos: &mut usize) -> Result<CompoundSelector, ()> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut comp = CompoundSelector::default();
    let mut matched_any = false;

    if *pos < len && (bytes[*pos].is_ascii_alphabetic() || bytes[*pos] == b'*') {
        let start = *pos;
        if bytes[*pos] == b'*' {
            *pos += 1;
        } else {
            while *pos < len && (bytes[*pos].is_ascii_alphanumeric() || bytes[*pos] == b'-') {
                *pos += 1;
            }
        }
        comp.tag = Some(input[start..*pos].to_ascii_lowercase());
        matched_any = true;
    }

    while *pos < len && !bytes[*pos].is_ascii_whitespace() && bytes[*pos] != b'>' {
        match bytes[*pos] {
            b'#' => {
                *pos += 1;
                let start = *pos;
                while *pos < len && is_ident_byte(bytes[*pos]) {
                    *pos += 1;
                }
                if *pos == start {
                    return Err(());
                }
                comp.id = Some(input[start..*pos].to_string());
                matched_any = true;
            }
            b'.' => {
                *pos += 1;
                let start = *pos;
                while *pos < len && is_ident_byte(bytes[*pos]) {
                    *pos += 1;
                }
                if *pos == start {
                    return Err(());
                }
                comp.classes.push(input[start..*pos].to_string());
                matched_any = true;
            }
            b'[' => {
                *pos += 1;
                let start = *pos;
                while *pos < len && is_ident_byte(bytes[*pos]) {
                    *pos += 1;
                }
                if *pos == start {
                    return Err(());
                }
                let attr_name = input[start..*pos].to_ascii_lowercase();
                while *pos < len && bytes[*pos].is_ascii_whitespace() {
                    *pos += 1;
                }
                let (op, val) = if *pos < len && bytes[*pos] == b']' {
                    *pos += 1;
                    (AttrOp::Exists, String::new())
                } else {
                    let op = if input[*pos..].starts_with("^=") {
                        *pos += 2;
                        AttrOp::StartsWith
                    } else if input[*pos..].starts_with("$=") {
                        *pos += 2;
                        AttrOp::EndsWith
                    } else if input[*pos..].starts_with("*=") {
                        *pos += 2;
                        AttrOp::Contains
                    } else if input[*pos..].starts_with("~=") {
                        *pos += 2;
                        AttrOp::WhitespaceWord
                    } else if bytes.get(*pos) == Some(&b'=') {
                        *pos += 1;
                        AttrOp::Exact
                    } else {
                        return Err(());
                    };
                    while *pos < len && bytes[*pos].is_ascii_whitespace() {
                        *pos += 1;
                    }
                    let val = if *pos < len && (bytes[*pos] == b'"' || bytes[*pos] == b'\'') {
                        let q = bytes[*pos];
                        *pos += 1;
                        let v_start = *pos;
                        while *pos < len && bytes[*pos] != q {
                            *pos += 1;
                        }
                        let s = &input[v_start..*pos];
                        if *pos < len && bytes[*pos] == q {
                            *pos += 1;
                        }
                        s.to_string()
                    } else {
                        let v_start = *pos;
                        while *pos < len && bytes[*pos] != b']' && !bytes[*pos].is_ascii_whitespace() {
                            *pos += 1;
                        }
                        input[v_start..*pos].to_string()
                    };
                    while *pos < len && bytes[*pos] != b']' {
                        *pos += 1;
                    }
                    if *pos >= len {
                        return Err(());
                    }
                    *pos += 1;
                    (op, val)
                };
                comp.attrs.push(AttrPredicate {
                    name: attr_name,
                    op,
                    value: val,
                });
                matched_any = true;
            }
            _ => return Err(()),
        }
    }

    if matched_any { Ok(comp) } else { Err(()) }
}

#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':')
}

// ============================================================================
// SECTION 6: PURE-RUST XML / RSS 2.0 FEED PARSER (BING RSS FALLBACK)
// ============================================================================

/// Lightweight XML element node for RSS/Atom SERP endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlElement {
    /// Local element name (lowercase, namespace prefix stripped if present).
    pub name: String,
    /// Child elements.
    pub children: Vec<XmlElement>,
    /// Text content accumulated inside this element.
    pub text: String,
}

impl XmlElement {
    /// Returns the first direct child with matching tag name.
    pub fn child(&self, name: &str) -> Option<&Self> {
        let target = name.to_ascii_lowercase();
        self.children.iter().find(|c| c.name == target)
    }

    /// Returns all direct children with matching tag name.
    pub fn children_named<'a>(&'a self, name: &str) -> Vec<&'a Self> {
        let target = name.to_ascii_lowercase();
        self.children.iter().filter(|c| c.name == target).collect()
    }

    /// Returns decoded trimmed text of child `name`, if non-empty.
    pub fn child_text(&self, name: &str) -> Option<String> {
        let c = self.child(name)?;
        let cleaned = normalize_whitespace(&c.text);
        if cleaned.is_empty() { None } else { Some(cleaned) }
    }
}

/// Parses an XML / RSS document into a root [`XmlElement`].
pub fn parse_xml_document(xml: &str) -> Result<XmlElement, SearchError> {
    let mut stack: Vec<XmlElement> = vec![XmlElement {
        name: "__root__".to_string(),
        children: Vec::new(),
        text: String::new(),
    }];
    let bytes = xml.as_bytes();
    let len = bytes.len();
    let mut pos = 0;

    while pos < len {
        let Some(rel_lt) = xml[pos..].find('<') else {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_html_entities(&xml[pos..]));
            }
            break;
        };
        if rel_lt > 0
            && let Some(top) = stack.last_mut()
        {
            top.text
                .push_str(&decode_html_entities(&xml[pos..pos + rel_lt]));
        }
        pos += rel_lt;
        if pos + 1 >= len {
            break;
        }
        if xml[pos..].starts_with("<!--") {
            if let Some(end) = xml[pos + 4..].find("-->") {
                pos += 4 + end + 3;
            } else {
                break;
            }
            continue;
        }
        if xml[pos..].starts_with("<![CDATA[") {
            let after = pos + 9;
            if let Some(end) = xml[after..].find("]]>") {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&xml[after..after + end]);
                }
                pos = after + end + 3;
            } else {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&xml[after..]);
                }
                break;
            }
            continue;
        }
        if matches!(bytes[pos + 1], b'?' | b'!') {
            if let Some(end) = xml[pos..].find('>') {
                pos += end + 1;
            } else {
                break;
            }
            continue;
        }
        if bytes[pos + 1] == b'/' {
            let name_start = pos + 2;
            let mut name_end = name_start;
            while name_end < len && is_tag_name_byte(bytes[name_end]) {
                name_end += 1;
            }
            let raw_name = &xml[name_start..name_end];
            let local = raw_name
                .rsplit_once(':')
                .map_or(raw_name, |(_, l)| l)
                .to_ascii_lowercase();
            if let Some(gt) = xml[pos..].find('>') {
                pos += gt + 1;
            } else {
                pos = len;
            }
            if stack.len() > 1 {
                // Pop matching element if near top
                if let Some(match_idx) = stack.iter().rposition(|el| el.name == local)
                    && match_idx > 0
                {
                    while stack.len() > match_idx {
                        let finished = stack.pop().unwrap_or(XmlElement {
                            name: String::new(),
                            children: Vec::new(),
                            text: String::new(),
                        });
                        if let Some(parent) = stack.last_mut() {
                            parent.children.push(finished);
                        }
                    }
                }
            }
            continue;
        }

        // Open XML tag
        let name_start = pos + 1;
        let mut name_end = name_start;
        while name_end < len && is_tag_name_byte(bytes[name_end]) {
            name_end += 1;
        }
        let raw_name = &xml[name_start..name_end];
        let local = raw_name
            .rsplit_once(':')
            .map_or(raw_name, |(_, l)| l)
            .to_ascii_lowercase();
        let (_, self_closing, next_pos) = parse_html_attributes(xml, name_end);
        pos = next_pos;
        if local.is_empty() {
            continue;
        }
        let el = XmlElement {
            name: local,
            children: Vec::new(),
            text: String::new(),
        };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(el);
            }
        } else if stack.len() < MAX_HTML_DEPTH {
            stack.push(el);
        }
    }

    while stack.len() > 1 {
        let finished = stack.pop().ok_or_else(|| {
            SearchError::ParseError("unexpected XML stack underflow".into())
        })?;
        if let Some(parent) = stack.last_mut() {
            parent.children.push(finished);
        }
    }

    let root = stack
        .pop()
        .ok_or_else(|| SearchError::ParseError("empty XML document".into()))?;
    if root.children.is_empty() {
        return Err(SearchError::ParseError("no XML root element found".into()));
    }
    Ok(root
        .children
        .into_iter()
        .next()
        .unwrap_or(XmlElement {
            name: String::new(),
            children: Vec::new(),
            text: String::new(),
        }))
}

// ============================================================================
// SECTION 7: CHROME MOBILE HEADER PROFILE & PER-ENGINE REQUEST BUILDER
// ============================================================================

/// Chrome Mobile Android header profile tailored for search engine requests so
/// queries pass modern TLS/HTTP2/Client-Hint checks without triggering bare-bot walls.
#[derive(Debug, Clone)]
pub struct SearchHeadersProfile {
    /// Underlying Chromium Android Client Hints profile.
    pub client_hints: ClientHintsProfile,
    /// Preferred `Accept-Language` list (e.g. `["en-US", "en"]`).
    pub languages: Vec<String>,
    /// Whether to include `DNT: 1` and `Sec-GPC: 1` for privacy-first providers.
    pub send_privacy_signals: bool,
    /// Whether to attach Google non-blocking consent cookies (`CONSENT`, `SOCS`) to
    /// avoid EU consent interstitials on headless HTTP fetches.
    pub include_consent_cookies: bool,
}

impl Default for SearchHeadersProfile {
    fn default() -> Self {
        Self::chrome_mobile_android(134)
    }
}

impl SearchHeadersProfile {
    /// Creates an authentic Chrome Mobile Android profile (e.g., Chrome 134 on Pixel 8 / Android 14).
    pub fn chrome_mobile_android(chrome_major: u32) -> Self {
        let mut hints = ClientHintsProfile::chrome_android(chrome_major);
        hints.platform_version = "14.0.0".to_string();
        hints.model = "Pixel 8".to_string();
        hints.user_agent = format!(
            "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{chrome_major}.0.0.0 Mobile Safari/537.36"
        );
        Self {
            client_hints: hints,
            languages: vec!["en-US".to_string(), "en".to_string()],
            send_privacy_signals: false,
            include_consent_cookies: true,
        }
    }

    /// Builds a clean header vector for a specific [`SearchResolutionStep`] and target URL.
    pub fn build_headers_for_step(
        &self,
        step: SearchResolutionStep,
        target_url: &str,
        query: &SearchQuery,
    ) -> Vec<(String, String)> {
        let lang_primary = query.language.trim();
        let lang_short = query.primary_lang();
        let mut langs: Vec<String> = Vec::new();
        if !lang_primary.is_empty() {
            langs.push(lang_primary.to_string());
        }
        if !lang_short.is_empty() && !langs.iter().any(|l| l.eq_ignore_ascii_case(lang_short)) {
            langs.push(lang_short.to_string());
        }
        for fallback in &self.languages {
            if !langs.iter().any(|l| l.eq_ignore_ascii_case(fallback)) {
                langs.push(fallback.clone());
            }
        }
        let lang_refs: Vec<&str> = langs.iter().map(String::as_str).collect();

        let (dest, mode, initiator_url) = match step {
            SearchResolutionStep::BraveSuggestApi => (
                FetchDestination::Empty,
                FetchMode::Cors,
                Some("https://search.brave.com/"),
            ),
            SearchResolutionStep::BingRssXml => (
                FetchDestination::Document,
                FetchMode::Navigate,
                Some("https://www.bing.com/"),
            ),
            _ if query.page > 1 => (
                FetchDestination::Document,
                FetchMode::Navigate,
                Some(step.serving_provider().primary_origin()),
            ),
            _ => (FetchDestination::Document, FetchMode::Navigate, None),
        };

        let mut extra: Vec<(String, String)> = Vec::new();

        // Explicit Client Hints required by Google / Brave / Bing mobile bot filters
        extra.push(("Sec-CH-UA".to_string(), self.client_hints.sec_ch_ua()));
        extra.push((
            "Sec-CH-UA-Mobile".to_string(),
            self.client_hints.sec_ch_ua_mobile().to_string(),
        ));
        extra.push((
            "Sec-CH-UA-Platform".to_string(),
            self.client_hints.sec_ch_ua_platform(),
        ));
        extra.push((
            "Sec-CH-UA-Platform-Version".to_string(),
            format!("\"{}\"", self.client_hints.platform_version),
        ));
        extra.push((
            "Sec-CH-UA-Model".to_string(),
            format!("\"{}\"", self.client_hints.model),
        ));

        match step {
            SearchResolutionStep::GoogleDirect => {
                extra.push((
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8".to_string(),
                ));
                if self.include_consent_cookies {
                    extra.push((
                        "Cookie".to_string(),
                        "CONSENT=YES+cb.20240101-04-p0.en+FX+999; SOCS=CAISHAgBEhJnd3NfMjAyNDAxMDEtMF9SQzIaAmVuIAEaBgiA_LCsBg".to_string(),
                    ));
                }
            }
            SearchResolutionStep::GoogleMobileHtml => {
                // Classic gbv=1 mobile HTML responds cleanly to Chrome Mobile UA without JS challenge
                extra.push((
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
                ));
                if self.include_consent_cookies {
                    extra.push((
                        "Cookie".to_string(),
                        "CONSENT=YES+cb.20240101-04-p0.en+FX+999".to_string(),
                    ));
                }
            }
            SearchResolutionStep::BraveDirectHtml | SearchResolutionStep::BraveAndroidHtml => {
                extra.push((
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8".to_string(),
                ));
                extra.push(("Cache-Control".to_string(), "max-age=0".to_string()));
            }
            SearchResolutionStep::BraveSuggestApi => {
                extra.push((
                    "Accept".to_string(),
                    "application/json, text/plain, */*".to_string(),
                ));
            }
            SearchResolutionStep::BingDirectHtml => {
                extra.push((
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8".to_string(),
                ));
                if self.include_consent_cookies {
                    let safe_param = match query.safe_search {
                        SafeSearchLevel::Off => "OFF",
                        SafeSearchLevel::Moderate => "DEMOTE",
                        SafeSearchLevel::Strict => "STRICT",
                    };
                    extra.push((
                        "Cookie".to_string(),
                        format!("SRCHHPGUSR=SRCHLANG={lang_short}&ADLT={safe_param}&NRSLT=10"),
                    ));
                }
            }
            SearchResolutionStep::BingRssXml => {
                extra.push((
                    "Accept".to_string(),
                    "application/rss+xml, application/xml;q=0.9, text/xml;q=0.8".to_string(),
                ));
            }
            SearchResolutionStep::DuckDuckGoHtml | SearchResolutionStep::DuckDuckGoLite => {
                extra.push((
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
                ));
                extra.push(("DNT".to_string(), "1".to_string()));
                extra.push(("Sec-GPC".to_string(), "1".to_string()));
            }
            SearchResolutionStep::EcosiaDirectHtml | SearchResolutionStep::EcosiaMobileHtml => {
                extra.push((
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,*/*;q=0.8".to_string(),
                ));
                extra.push(("DNT".to_string(), "1".to_string()));
            }
            SearchResolutionStep::GoogleCustomSearchApi => {
                extra.push(("Accept".to_string(), "application/json".to_string()));
            }
            SearchResolutionStep::StartpageSyndicated
            | SearchResolutionStep::StartpageDirectHtml
            | SearchResolutionStep::StartpageLiteSearch => {
                extra.push((
                    "Accept".to_string(),
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8".to_string(),
                ));
                extra.push(("DNT".to_string(), "1".to_string()));
                extra.push(("Sec-GPC".to_string(), "1".to_string()));
            }
        }

        if self.send_privacy_signals && !extra.iter().any(|(k, _)| k.eq_ignore_ascii_case("DNT")) {
            extra.push(("DNT".to_string(), "1".to_string()));
        }

        let builder = ChromeHeaderBuilder::new(self.client_hints.clone())
            .with_languages(&lang_refs)
            .with_zstd(true)
            .with_priority_header(true);

        match builder.build_headers("GET", target_url, initiator_url, dest, mode, true, &extra) {
            Ok(mut hdrs) => {
                // Ensure Chrome Mobile `Sec-Fetch-User: ?1` on top-level document navigations
                if dest == FetchDestination::Document
                    && !hdrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-user"))
                {
                    hdrs.push(("Sec-Fetch-User".to_string(), "?1".to_string()));
                }
                hdrs
            }
            Err(_) => {
                let mut fallback = vec![
                    ("User-Agent".to_string(), self.client_hints.user_agent.clone()),
                    ("Sec-CH-UA".to_string(), self.client_hints.sec_ch_ua()),
                    (
                        "Sec-CH-UA-Mobile".to_string(),
                        self.client_hints.sec_ch_ua_mobile().to_string(),
                    ),
                    (
                        "Sec-CH-UA-Platform".to_string(),
                        self.client_hints.sec_ch_ua_platform(),
                    ),
                    ("Sec-Fetch-Dest".to_string(), "document".to_string()),
                    ("Sec-Fetch-Mode".to_string(), "navigate".to_string()),
                    ("Sec-Fetch-Site".to_string(), "none".to_string()),
                    ("Sec-Fetch-User".to_string(), "?1".to_string()),
                    (
                        "Accept-Language".to_string(),
                        format!("{},en;q=0.9", query.language),
                    ),
                    (
                        "Accept-Encoding".to_string(),
                        "gzip, deflate, br, zstd".to_string(),
                    ),
                ];
                fallback.extend(extra);
                fallback
            }
        }
    }
}

/// A ready-to-dispatch HTTP GET search request for one step of a provider's chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltSearchRequest {
    /// User-requested provider.
    pub requested_provider: SearchProvider,
    /// Resolution step this request represents.
    pub step: SearchResolutionStep,
    /// Underlying provider serving this URL.
    pub serving_provider: SearchProvider,
    /// Fully constructed HTTPS URL.
    pub url: String,
    /// Canonical Chrome Mobile HTTP headers.
    pub headers: Vec<(String, String)>,
}

/// Builds ordered per-provider search requests with Chrome Mobile headers.
#[derive(Debug, Clone, Default)]
pub struct SearchRequestBuilder {
    /// Chrome Mobile header profile.
    pub profile: SearchHeadersProfile,
}

impl SearchRequestBuilder {
    /// Creates a builder with the specified [`SearchHeadersProfile`].
    pub fn new(profile: SearchHeadersProfile) -> Self {
        Self { profile }
    }

    /// Builds the ordered list of [`BuiltSearchRequest`]s for `query`.
    ///
    /// Strictly respects [`SearchProvider::resolution_chain`] so Google never
    /// emits a DuckDuckGo request and each engine remains isolated to its own
    /// endpoints (with Google permitted Startpage Google-syndicated index as its
    /// final step).
    pub fn build_chain(&self, query: &SearchQuery) -> Result<Vec<BuiltSearchRequest>, SearchError> {
        let effective = query.effective_query();
        if effective.trim().is_empty() {
            return Err(SearchError::EmptyQuery);
        }

        let chain = query.provider.resolution_chain();
        let mut out = Vec::with_capacity(chain.len());
        for &step in chain {
            let url = self.build_url_for_step(step, query, &effective)?;
            let headers = self.profile.build_headers_for_step(step, &url, query);
            out.push(BuiltSearchRequest {
                requested_provider: query.provider,
                step,
                serving_provider: step.serving_provider(),
                url,
                headers,
            });
        }
        Ok(out)
    }

    /// Builds the primary request (first step in the provider's chain).
    pub fn build_primary(&self, query: &SearchQuery) -> Result<BuiltSearchRequest, SearchError> {
        let chain = self.build_chain(query)?;
        chain
            .into_iter()
            .next()
            .ok_or(SearchError::EmptyQuery)
    }

    /// Builds the exact URL for a single [`SearchResolutionStep`].
    pub fn build_url_for_step(
        &self,
        step: SearchResolutionStep,
        query: &SearchQuery,
        effective_query: &str,
    ) -> Result<String, SearchError> {
        let q_enc = url_encode_plus(effective_query);
        let lang = query.primary_lang();
        let page_offset_10 = (query.page.saturating_sub(1)) * 10;

        let url = match step {
            SearchResolutionStep::GoogleDirect => {
                let mut params = vec![
                    format!("q={q_enc}"),
                    format!("hl={}", url_encode(lang)),
                    format!("safe={}", query.safe_search.google_param()),
                    "igu=1".to_string(),
                    "pws=0".to_string(),
                    "nfpr=0".to_string(),
                ];
                if let Some(gl) = query.region.google_gl() {
                    params.push(format!("gl={gl}"));
                }
                if page_offset_10 > 0 {
                    params.push(format!("start={page_offset_10}"));
                }
                if let Some(tbs) = query.time_range.google_tbs() {
                    params.push(format!("tbs={}", url_encode(tbs)));
                } else if query.verbatim {
                    params.push("tbs=li:1".to_string());
                }
                format!("https://www.google.com/search?{}", params.join("&"))
            }
            SearchResolutionStep::GoogleMobileHtml => {
                let mut params = vec![
                    format!("q={q_enc}"),
                    "gbv=1".to_string(),
                    format!("hl={}", url_encode(lang)),
                    format!("safe={}", query.safe_search.google_param()),
                    "ie=UTF-8".to_string(),
                    "oe=UTF-8".to_string(),
                ];
                if let Some(gl) = query.region.google_gl() {
                    params.push(format!("gl={gl}"));
                }
                if page_offset_10 > 0 {
                    params.push(format!("start={page_offset_10}"));
                }
                if let Some(tbs) = query.time_range.google_tbs() {
                    params.push(format!("tbs={}", url_encode(tbs)));
                }
                format!("https://www.google.com/search?{}", params.join("&"))
            }
            SearchResolutionStep::StartpageSyndicated
            | SearchResolutionStep::StartpageDirectHtml => {
                let mut params = vec![
                    format!("query={q_enc}"),
                    "cat=web".to_string(),
                    "pl=opensearch".to_string(),
                    format!("language={}", startpage_language_name(lang)),
                    "prfe=off".to_string(),
                    format!("abd={}", query.safe_search.startpage_param()),
                ];
                if query.page > 1 {
                    params.push(format!("page={}", query.page));
                }
                if let Some(wd) = query.time_range.startpage_with_date() {
                    params.push(format!("with_date={wd}"));
                }
                format!("https://www.startpage.com/sp/search?{}", params.join("&"))
            }
            SearchResolutionStep::GoogleCustomSearchApi => {
                format!("https://www.googleapis.com/customsearch/v1?q={q_enc}&hl={lang}")
            }
            SearchResolutionStep::StartpageLiteSearch => {
                let mut params = vec![
                    format!("query={q_enc}"),
                    "cat=web".to_string(),
                    format!("language={}", startpage_language_name(lang)),
                ];
                if query.page > 1 {
                    params.push(format!("page={}", query.page));
                }
                format!("https://www.startpage.com/do/dsearch?{}", params.join("&"))
            }
            SearchResolutionStep::BraveDirectHtml => {
                let mut params = vec![
                    format!("q={q_enc}"),
                    "source=web".to_string(),
                    format!("safesearch={}", query.safe_search.brave_param()),
                ];
                if query.page > 1 {
                    params.push(format!("offset={}", query.page - 1));
                }
                if let Some(tf) = query.time_range.brave_tf() {
                    params.push(format!("tf={tf}"));
                }
                if let Some(cc) = query.region.country_code() {
                    params.push(format!("country={}", cc.to_ascii_lowercase()));
                }
                format!("https://search.brave.com/search?{}", params.join("&"))
            }
            SearchResolutionStep::BraveAndroidHtml => {
                let mut params = vec![
                    format!("q={q_enc}"),
                    "source=android".to_string(),
                    format!("safesearch={}", query.safe_search.brave_param()),
                ];
                if query.page > 1 {
                    params.push(format!("offset={}", query.page - 1));
                }
                if let Some(tf) = query.time_range.brave_tf() {
                    params.push(format!("tf={tf}"));
                }
                format!("https://search.brave.com/search?{}", params.join("&"))
            }
            SearchResolutionStep::BraveSuggestApi => {
                format!("https://search.brave.com/api/suggest?q={q_enc}&rich=true&source=web")
            }
            SearchResolutionStep::BingDirectHtml => {
                let first = page_offset_10 + 1;
                let mut params = vec![
                    format!("q={q_enc}"),
                    format!("setlang={}", url_encode(lang)),
                    format!("adlt={}", query.safe_search.bing_param()),
                    format!("first={first}"),
                    "FORM=QBLH".to_string(),
                ];
                if let Some(cc) = query.region.bing_cc() {
                    params.push(format!("cc={cc}"));
                }
                if let Some(flt) = query.time_range.bing_filters() {
                    params.push(format!("filters={}", url_encode(flt)));
                }
                format!("https://www.bing.com/search?{}", params.join("&"))
            }
            SearchResolutionStep::BingRssXml => {
                let first = page_offset_10 + 1;
                let mut params = vec![
                    format!("q={q_enc}"),
                    "format=rss".to_string(),
                    "count=15".to_string(),
                    format!("first={first}"),
                    format!("setlang={}", url_encode(lang)),
                ];
                if let Some(cc) = query.region.bing_cc() {
                    params.push(format!("cc={cc}"));
                }
                format!("https://www.bing.com/search?{}", params.join("&"))
            }
            SearchResolutionStep::DuckDuckGoHtml => {
                let mut params = vec![
                    format!("q={q_enc}"),
                    format!("kl={}", url_encode(&query.region.ddg_kl())),
                    format!("kp={}", query.safe_search.ddg_kp_param()),
                ];
                if page_offset_10 > 0 {
                    params.push(format!("s={page_offset_10}"));
                    params.push("dc=1".to_string());
                }
                if let Some(df) = query.time_range.ddg_df() {
                    params.push(format!("df={df}"));
                }
                format!("https://html.duckduckgo.com/html/?{}", params.join("&"))
            }
            SearchResolutionStep::DuckDuckGoLite => {
                let mut params = vec![
                    format!("q={q_enc}"),
                    format!("kl={}", url_encode(&query.region.ddg_kl())),
                    format!("kp={}", query.safe_search.ddg_kp_param()),
                ];
                if page_offset_10 > 0 {
                    params.push(format!("s={page_offset_10}"));
                }
                if let Some(df) = query.time_range.ddg_df() {
                    params.push(format!("df={df}"));
                }
                format!("https://lite.duckduckgo.com/lite/?{}", params.join("&"))
            }
            SearchResolutionStep::EcosiaDirectHtml => {
                let mut params = vec![
                    "method=index".to_string(),
                    format!("q={q_enc}"),
                ];
                if query.page > 1 {
                    params.push(format!("p={}", query.page - 1));
                }
                format!("https://www.ecosia.org/search?{}", params.join("&"))
            }
            SearchResolutionStep::EcosiaMobileHtml => {
                let mut params = vec![format!("q={q_enc}"), "tt=m".to_string()];
                if query.page > 1 {
                    params.push(format!("p={}", query.page - 1));
                }
                format!("https://www.ecosia.org/search?{}", params.join("&"))
            }
        };

        Url::parse(&url).map_err(|e| SearchError::InvalidUrl(format!("{e:?}")))?;
        Ok(url)
    }
}

fn startpage_language_name(lang_code: &str) -> &'static str {
    match lang_code.to_ascii_lowercase().as_str() {
        "de" => "deutsch",
        "fr" => "francais",
        "es" => "espanol",
        "it" => "italiano",
        "pt" => "portugues",
        "nl" => "nederlands",
        "ja" => "nihongo",
        _ => "english",
    }
}

// ============================================================================
// SECTION 8: TRACKING URL UNWRAPPER & AD/INTERNAL LINK CLASSIFIER
// ============================================================================

/// Classification of how an extracted link was unwrapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackingWrapperKind {
    /// Already a direct canonical URL.
    Direct,
    /// Protocol-relative `//example.com/...` normalized to `https://`.
    ProtocolRelative,
    /// Google `/url?q=...` or `/url?url=...`.
    GoogleRedirect,
    /// Google AMP path `/amp/s/...` or `/amp/...`.
    GoogleAmp,
    /// Bing `/ck/a?...&u=a1<base64url>`.
    BingClickBase64,
    /// DuckDuckGo `/l/?uddg=...`.
    DuckDuckGoRedirect,
    /// Startpage `/do/asearch` or `/av/proxy-url` or `/sp/proxy`.
    StartpageProxy,
    /// Ecosia `/r?u=...`.
    EcosiaRedirect,
    /// Brave `/rd?url=...`.
    BraveRedirect,
    /// Sponsored / ad redirect link (`/aclk`, `/aclick`, `/y.js`).
    SponsoredAdRedirect,
}

/// Result of unwrapping a SERP result link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwrappedUrl {
    /// Clean canonical `http://` or `https://` URL.
    pub url: String,
    /// Wrapper format detected during unwrapping.
    pub wrapper_kind: TrackingWrapperKind,
    /// `true` if this link was an ad/sponsored click tracker.
    pub is_ad_tracker: bool,
    /// `true` if this link came from an AMP wrapper.
    pub is_amp: bool,
}

/// Unwraps tracking/redirect wrappers used by Google, Bing, DuckDuckGo,
/// Startpage, Ecosia, and Brave, returning a safe canonical HTTP(S) URL or `None`.
pub fn unwrap_tracking_url(raw_href: &str, context_provider: SearchProvider) -> Option<UnwrappedUrl> {
    let mut current = decode_html_entities(raw_href.trim());
    if current.is_empty() || current.starts_with('#') {
        return None;
    }

    let lower_init = current.to_ascii_lowercase();
    if lower_init.starts_with("javascript:")
        || lower_init.starts_with("data:")
        || lower_init.starts_with("vbscript:")
        || lower_init.starts_with("mailto:")
        || lower_init.starts_with("tel:")
    {
        return None;
    }

    let mut wrapper_kind = TrackingWrapperKind::Direct;
    let mut is_ad_tracker = false;
    let mut is_amp = false;

    for _hop in 0..5 {
        let trimmed = current.trim();
        if trimmed.is_empty() {
            return None;
        }

        // Normalize protocol-relative URLs immediately so `Url::parse` works
        if trimmed.starts_with("//") {
            current = format!("https:{trimmed}");
            if wrapper_kind == TrackingWrapperKind::Direct {
                wrapper_kind = TrackingWrapperKind::ProtocolRelative;
            }
            continue;
        }

        // Resolve provider-relative paths against the provider's primary origin
        let absolute = if trimmed.starts_with('/') {
            let origin = context_provider.primary_origin();
            format!("{origin}{trimmed}")
        } else if !trimmed.contains("://") {
            // Bare domain like `example.org/foo` isn't expected in real hrefs, skip ambiguous relative paths
            return None;
        } else {
            trimmed.to_string()
        };

        let Ok(parsed) = Url::parse(&absolute) else {
            return None;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let host = parsed.host().unwrap_or("").to_ascii_lowercase();
        let path = parsed.path();

        // 1. Ad / sponsored redirect paths across engines
        if is_ad_redirect_host_path(&host, path) {
            is_ad_tracker = true;
            wrapper_kind = TrackingWrapperKind::SponsoredAdRedirect;
            if let Some(ad_target) = extract_any_query_param(&absolute, &["adurl", "u", "url", "q"])
                && ad_target != absolute
            {
                current = ad_target;
                continue;
            }
            return None;
        }

        // 2. Google redirect wrappers
        if is_google_host(&host) {
            if path == "/url" || path == "/local_url" {
                if let Some(target) = extract_any_query_param(&absolute, &["q", "url", "u"]) {
                    wrapper_kind = TrackingWrapperKind::GoogleRedirect;
                    current = target;
                    continue;
                }
                return None;
            }
            if path == "/imgres"
                && let Some(target) = extract_any_query_param(&absolute, &["imgrefurl", "imgurl"])
            {
                wrapper_kind = TrackingWrapperKind::GoogleRedirect;
                current = target;
                continue;
            }
            if let Some(amp_rest) = path.strip_prefix("/amp/s/") {
                is_amp = true;
                wrapper_kind = TrackingWrapperKind::GoogleAmp;
                current = format!("https://{amp_rest}");
                continue;
            }
            if let Some(amp_rest) = path.strip_prefix("/amp/")
                && amp_rest.contains('.')
            {
                is_amp = true;
                wrapper_kind = TrackingWrapperKind::GoogleAmp;
                current = format!("https://{amp_rest}");
                continue;
            }
            // Google internal links (`/search`, `/preferences`, `/sorry`, `accounts.google.com`, etc.)
            if is_google_internal_path(path, &host) {
                return None;
            }
        }

        // 3. Bing `/ck/a?...&u=a1<base64url>`
        if is_bing_host(&host) {
            if path.starts_with("/ck/a") {
                if let Some(u_val) = extract_query_param(&absolute, "u")
                    && let Some(decoded_bing) = decode_bing_ck_u_param(&u_val)
                {
                    wrapper_kind = TrackingWrapperKind::BingClickBase64;
                    current = decoded_bing;
                    continue;
                }
                return None;
            }
            if is_bing_internal_path(path, &host) {
                return None;
            }
        }

        // 4. DuckDuckGo `/l/?uddg=...`
        if is_ddg_host(&host) {
            if path == "/l/" || path == "/l" {
                if let Some(uddg) = extract_any_query_param(&absolute, &["uddg", "u"]) {
                    wrapper_kind = TrackingWrapperKind::DuckDuckGoRedirect;
                    current = uddg;
                    continue;
                }
                return None;
            }
            if is_ddg_internal_path(path, &host) {
                return None;
            }
        }

        // 5. Startpage `/do/asearch`, `/av/proxy-url`, `/sp/proxy`
        if is_startpage_host(&host) {
            if path.contains("proxy") || path.starts_with("/do/asearch") {
                if let Some(target) = extract_any_query_param(&absolute, &["url", "u", "q"]) {
                    wrapper_kind = TrackingWrapperKind::StartpageProxy;
                    current = target;
                    continue;
                }
                return None;
            }
            if is_startpage_internal_path(path) {
                return None;
            }
        }

        // 6. Ecosia `/r?u=...`
        if is_ecosia_host(&host) {
            if path == "/r" || path.starts_with("/r/") {
                if let Some(target) = extract_any_query_param(&absolute, &["u", "url"]) {
                    wrapper_kind = TrackingWrapperKind::EcosiaRedirect;
                    current = target;
                    continue;
                }
                return None;
            }
            if is_ecosia_internal_path(path) {
                return None;
            }
        }

        // 7. Brave internal / redirect paths
        if is_brave_host(&host) {
            if path == "/rd" || path.starts_with("/rd/") {
                if let Some(target) = extract_any_query_param(&absolute, &["url", "u"]) {
                    wrapper_kind = TrackingWrapperKind::BraveRedirect;
                    current = target;
                    continue;
                }
                return None;
            }
            if is_brave_internal_path(path) {
                return None;
            }
        }

        // Final safety check on target URL
        if !is_safe_http_url(&absolute) {
            return None;
        }
        return Some(UnwrappedUrl {
            url: parsed.as_str(),
            wrapper_kind,
            is_ad_tracker,
            is_amp,
        });
    }

    if is_safe_http_url(&current) {
        Some(UnwrappedUrl {
            url: current,
            wrapper_kind,
            is_ad_tracker,
            is_amp,
        })
    } else {
        None
    }
}

/// Decodes Bing's `u` click-tracking parameter (`a1aHR0cHM6Ly9...` -> `https://...`).
pub fn decode_bing_ck_u_param(u_param: &str) -> Option<String> {
    let trimmed = u_param.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Some(trimmed.to_string());
    }
    // Bing prefixes base64url payloads with `a1` (occasionally `a0` or `a2`)
    let payload = trimmed
        .strip_prefix("a1")
        .or_else(|| trimmed.strip_prefix("a0"))
        .or_else(|| trimmed.strip_prefix("a2"))
        .unwrap_or(trimmed);
    let bytes = decode_base64_url(payload)?;
    let decoded = String::from_utf8(bytes).ok()?;
    let clean = decoded.trim();
    if clean.starts_with("http://") || clean.starts_with("https://") {
        Some(clean.to_string())
    } else {
        None
    }
}

fn extract_any_query_param(url: &str, keys: &[&str]) -> Option<String> {
    for &key in keys {
        if let Some(val) = extract_query_param(url, key)
            && !val.trim().is_empty()
        {
            return Some(val);
        }
    }
    None
}

fn is_ad_redirect_host_path(host: &str, path: &str) -> bool {
    (is_google_host(host) && (path.starts_with("/aclk") || path.starts_with("/pagead/")))
        || (is_bing_host(host) && path.starts_with("/aclick"))
        || (is_ddg_host(host) && path.starts_with("/y.js"))
        || host == "www.googleadservices.com"
        || host == "googleadservices.com"
        || host == "doubleclick.net"
        || host.ends_with(".doubleclick.net")
}

fn is_google_host(host: &str) -> bool {
    host == "google.com"
        || host.ends_with(".google.com")
        || host.starts_with("www.google.")
        || host.starts_with("google.co.")
}

fn is_google_internal_path(path: &str, host: &str) -> bool {
    host.starts_with("accounts.google.")
        || host.starts_with("support.google.")
        || host.starts_with("policies.google.")
        || host.starts_with("consent.google.")
        || path.starts_with("/search")
        || path.starts_with("/preferences")
        || path.starts_with("/sorry")
        || path.starts_with("/advanced_search")
        || path.starts_with("/setprefs")
        || path.starts_with("/intl/")
        || path.starts_with("/tools/")
        || path == "/"
}

fn is_bing_host(host: &str) -> bool {
    host == "bing.com" || host.ends_with(".bing.com")
}

fn is_bing_internal_path(path: &str, host: &str) -> bool {
    host.starts_with("go.microsoft.")
        || path.starts_with("/search")
        || path.starts_with("/images/")
        || path.starts_with("/videos/")
        || path.starts_with("/news/")
        || path.starts_with("/account")
        || path.starts_with("/rewards")
        || path == "/"
}

fn is_ddg_host(host: &str) -> bool {
    host == "duckduckgo.com" || host.ends_with(".duckduckgo.com")
}

fn is_ddg_internal_path(path: &str, _host: &str) -> bool {
    path.starts_with("/html")
        || path.starts_with("/lite")
        || path.starts_with("/settings")
        || path.starts_with("/about")
        || path == "/"
}

fn is_startpage_host(host: &str) -> bool {
    host == "startpage.com" || host.ends_with(".startpage.com")
}

fn is_startpage_internal_path(path: &str) -> bool {
    path.starts_with("/sp/")
        || path.starts_with("/do/")
        || path.starts_with("/en/")
        || path == "/"
}

fn is_ecosia_host(host: &str) -> bool {
    host == "ecosia.org" || host.ends_with(".ecosia.org")
}

fn is_ecosia_internal_path(path: &str) -> bool {
    path.starts_with("/search") || path.starts_with("/settings") || path == "/"
}

fn is_brave_host(host: &str) -> bool {
    host == "search.brave.com" || host == "brave.com"
}

fn is_brave_internal_path(path: &str) -> bool {
    path.starts_with("/search")
        || path.starts_with("/images")
        || path.starts_with("/news")
        || path.starts_with("/videos")
        || path.starts_with("/settings")
        || path == "/"
}

// ============================================================================
// SECTION 9: PER-ENGINE BOT-WALL, JS-CHALLENGE & EMPTY-SERP DETECTOR
// ============================================================================

/// Outcome of inspecting an HTTP search response for bot walls or empty shells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WallDetectionResult {
    /// Response looks like a legitimate SERP or feed.
    Clean,
    /// Response is an anti-bot CAPTCHA, JS challenge, consent gate, or empty shell.
    Blocked(WallReason),
}

impl WallDetectionResult {
    /// Returns `true` if the response is blocked/unusable.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked(_))
    }

    /// Returns the [`WallReason`] if blocked.
    pub fn reason(&self) -> Option<&WallReason> {
        if let Self::Blocked(r) = self {
            Some(r)
        } else {
            None
        }
    }
}

/// Structural anti-bot wall and empty-SERP detector with zero false positives on
/// queries containing security keywords (e.g. `"bypass cloudflare captcha"`).
pub struct SearchWallDetector;

impl SearchWallDetector {
    /// Evaluates HTTP status, final URL, and response body for `provider`.
    pub fn detect(
        provider: SearchProvider,
        http_status: u16,
        final_url: &str,
        body: &str,
    ) -> WallDetectionResult {
        if matches!(http_status, 401 | 403 | 418 | 429 | 451 | 503) {
            return WallDetectionResult::Blocked(WallReason::HttpBlocked(http_status));
        }

        let trimmed = body.trim();
        if trimmed.is_empty() || trimmed.len() < 48 {
            return WallDetectionResult::Blocked(WallReason::EmptyOrNoSerpShell);
        }

        // XML RSS feeds (Bing RSS) have their own structural check
        if trimmed.starts_with("<?xml") || trimmed.contains("<rss") {
            return if trimmed.contains("<item>") || trimmed.contains("<entry>") {
                WallDetectionResult::Clean
            } else {
                WallDetectionResult::Blocked(WallReason::EmptyOrNoSerpShell)
            };
        }

        // JSON suggest payloads (Brave Suggest API)
        if trimmed.starts_with('[') || trimmed.starts_with('{') {
            return if trimmed.len() > 4 && (trimmed.contains("http") || trimmed.contains('[')) {
                WallDetectionResult::Clean
            } else {
                WallDetectionResult::Blocked(WallReason::EmptyOrNoSerpShell)
            };
        }

        let doc = HtmlDocument::parse(trimmed);
        Self::detect_on_parsed_html(provider, final_url, trimmed, &doc)
    }

    /// Inspects an already-parsed [`HtmlDocument`] to avoid double-parsing inside the pipeline.
    pub fn detect_on_parsed_html(
        provider: SearchProvider,
        final_url: &str,
        raw_html: &str,
        doc: &HtmlDocument,
    ) -> WallDetectionResult {
        let lower_url = final_url.to_ascii_lowercase();
        let lower_title = doc.title_text().unwrap_or_default().to_ascii_lowercase();

        // Check structural presence of organic results FIRST: if genuine result containers exist,
        // security keywords inside result snippets (e.g. searching "cloudflare captcha") must NOT
        // falsely trip the detector.
        let has_serp_results = has_structural_serp_containers(provider, doc);

        // Generic Cloudflare / Turnstile interstitial check (when title or challenge DOM matches)
        if !has_serp_results
            && (lower_title.contains("just a moment")
                || lower_title.contains("attention required")
                || doc.select_first("#cf-challenge-running").is_some()
                || doc.select_first("form#challenge-form").is_some()
                || doc.select_first("div.cf-browser-verification").is_some()
                || raw_html.contains("challenges.cloudflare.com/turnstile"))
        {
            return WallDetectionResult::Blocked(WallReason::CloudflareOrPowChallenge);
        }

        match provider {
            SearchProvider::Google => {
                if lower_url.contains("/sorry/") || lower_url.contains("sorry.google.") {
                    return WallDetectionResult::Blocked(WallReason::GoogleSorryCaptcha);
                }
                if lower_url.contains("consent.google.") && !has_serp_results {
                    return WallDetectionResult::Blocked(WallReason::GoogleConsentWall);
                }
                if !has_serp_results {
                    if doc.select_first("#captcha-form").is_some()
                        || doc.select_first("div.g-recaptcha").is_some()
                        || raw_html.contains("Our systems have detected unusual traffic")
                        || raw_html.contains("unusual traffic from your computer network")
                    {
                        return WallDetectionResult::Blocked(WallReason::GoogleSorryCaptcha);
                    }
                    if raw_html.contains("/httpservice/retry/enablejs")
                        || raw_html.contains("enablejs") && doc.select("a[href]").len() <= 5
                        || lower_title.contains("before you continue to google")
                    {
                        if lower_title.contains("before you continue") {
                            return WallDetectionResult::Blocked(WallReason::GoogleConsentWall);
                        }
                        return WallDetectionResult::Blocked(WallReason::GoogleJsChallenge);
                    }
                    if raw_html.contains("Please click here if you are not redirected") {
                        return WallDetectionResult::Blocked(WallReason::GoogleJsChallenge);
                    }
                }
            }
            SearchProvider::Brave => {
                if !has_serp_results
                    && (raw_html.contains("PoW") && raw_html.contains("challenge")
                        || lower_title.contains("captcha")
                        || lower_title.contains("security check")
                        || doc.select_first("form[action*='captcha']").is_some()
                        || raw_html.contains("Rate limit exceeded"))
                {
                    return WallDetectionResult::Blocked(WallReason::CloudflareOrPowChallenge);
                }
            }
            SearchProvider::Bing => {
                if !has_serp_results
                    && (doc.select_first("#b_captcha").is_some()
                        || doc.select_first("div.b_captcha").is_some()
                        || lower_title.contains("one last step")
                        || raw_html.contains("Please solve the challenge")
                        || raw_html.contains("Are you a robot?"))
                {
                    return WallDetectionResult::Blocked(WallReason::ProviderCaptcha(
                        "Bing anti-bot challenge".into(),
                    ));
                }
            }
            SearchProvider::DuckDuckGo => {
                if !has_serp_results
                    && (doc.select_first(".anomaly-modal").is_some()
                        || doc.select_first("form#challenge-form").is_some()
                        || lower_url.contains("cc=bot")
                        || raw_html.contains("bots use DuckDuckGo too")
                        || raw_html.contains("Select all squares containing"))
                {
                    return WallDetectionResult::Blocked(WallReason::ProviderCaptcha(
                        "DuckDuckGo anomaly challenge".into(),
                    ));
                }
            }
            SearchProvider::Ecosia => {
                if !has_serp_results
                    && (lower_title.contains("just a moment")
                        || lower_title.contains("are you human")
                        || doc.select_first("div.g-recaptcha").is_some()
                        || raw_html.contains("cf_chl_opt"))
                {
                    return WallDetectionResult::Blocked(WallReason::CloudflareOrPowChallenge);
                }
            }
            SearchProvider::Startpage => {
                if !has_serp_results
                    && (lower_title.contains("captcha")
                        || lower_title.contains("verify")
                        || doc.select_first("form[action*='captcha']").is_some()
                        || raw_html.contains("Please verify you are human"))
                {
                    return WallDetectionResult::Blocked(WallReason::ProviderCaptcha(
                        "Startpage verification gate".into(),
                    ));
                }
            }
        }

        if !has_serp_results && doc.select("a[href]").len() < 2 {
            return WallDetectionResult::Blocked(WallReason::EmptyOrNoSerpShell);
        }

        WallDetectionResult::Clean
    }
}

/// Convenience helper returning `true` if `body` is a search wall, JS challenge,
/// or empty non-SERP shell for `provider`.
pub fn is_search_wall_or_empty(
    provider: SearchProvider,
    http_status: u16,
    final_url: &str,
    body: &str,
) -> bool {
    SearchWallDetector::detect(provider, http_status, final_url, body).is_blocked()
}

fn has_structural_serp_containers(provider: SearchProvider, doc: &HtmlDocument) -> bool {
    match provider {
        SearchProvider::Google => {
            !doc.select("div.g, div.MjjYud, div.tF2Cxc, div.ZINbbc, div.N54PNb, div.xpdopen")
                .is_empty()
                || !doc.select("a[href^='/url?']").is_empty()
        }
        SearchProvider::Startpage => {
            !doc.select("div.w-gl__result, div.result, a.w-gl__result-title, a.result-link")
                .is_empty()
        }
        SearchProvider::Brave => {
            !doc.select("div.snippet[data-type='web'], div#results div.snippet, div.fdb, a.heading-serpresult, a.result-header")
                .is_empty()
                || doc.any_script_contains("\"type\":\"web\"")
        }
        SearchProvider::Bing => {
            !doc.select("ol#b_results li.b_algo, li.b_algo, li.b_ans").is_empty()
        }
        SearchProvider::DuckDuckGo => {
            !doc.select("div.result, div.results_links, a.result__a, a.result-link, td.result-snippet")
                .is_empty()
        }
        SearchProvider::Ecosia => {
            !doc.select("div.result, article.result, div[data-test-id='mainline-result-web'], a[data-test-id='result-link'], div.result__title")
                .is_empty()
                || doc.select_first("script#__NEXT_DATA__").is_some()
        }
    }
}

// ============================================================================
// SECTION 10: UNIFIED SERP DATA MODEL & PER-ENGINE DEDICATED EXTRACTORS
// ============================================================================

/// A secondary sitelink nested beneath a primary organic result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sitelink {
    /// Sitelink anchor text.
    pub title: String,
    /// Unwrapped target URL.
    pub url: String,
    /// Optional short sitelink description.
    pub snippet: String,
}

/// A single organic search result item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerpResultItem {
    /// 1-based rank position in the result list.
    pub rank: usize,
    /// Clean decoded result title.
    pub title: String,
    /// Unwrapped canonical HTTP(S) target URL.
    pub url: String,
    /// Clean human-readable breadcrumb (e.g. `doc.rust-lang.org › book`).
    pub display_url: String,
    /// Clean text snippet / description.
    pub snippet: String,
    /// Optional extracted publication/update date string.
    pub published_date: Option<String>,
    /// Nested sitelinks, if present.
    pub sitelinks: Vec<Sitelink>,
    /// Bare domain for favicon/badge display.
    pub favicon_host: String,
    /// Whether the underlying result was unwrapped from an AMP path.
    pub is_amp: bool,
}

/// Knowledge graph / entity sidebar panel extracted from SERP HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgePanel {
    /// Entity title (e.g., `"Rust (programming language)"`).
    pub title: String,
    /// Entity subtitle / category (e.g., `"Programming language"`).
    pub subtitle: Option<String>,
    /// Summary description.
    pub description: String,
    /// Attribution source name (e.g., `"Wikipedia"`).
    pub source_name: Option<String>,
    /// Unwrapped source URL.
    pub source_url: Option<String>,
    /// Optional thumbnail/entity image URL.
    pub image_url: Option<String>,
    /// Key-value entity facts (e.g., `("Designed by", "Graydon Hoare")`).
    pub facts: Vec<(String, String)>,
}

/// Classification of an extracted Instant Answer / Zero-Click box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstantAnswerKind {
    Calculator,
    Weather,
    Dictionary,
    Conversion,
    DirectAnswer,
    CodeSnippet,
    WikiSummary,
}

impl InstantAnswerKind {
    /// Short badge label for the rendered instant-answer card.
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Calculator => "Calculator",
            Self::Weather => "Weather",
            Self::Dictionary => "Definition",
            Self::Conversion => "Converter",
            Self::DirectAnswer => "Quick Answer",
            Self::CodeSnippet => "Code",
            Self::WikiSummary => "Summary",
        }
    }
}

/// Instant Answer / Featured Snippet / Calculator / Weather box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstantAnswer {
    /// Category of instant answer.
    pub kind: InstantAnswerKind,
    /// Heading or expression (e.g. `"2 + 2"` or `"Weather in Tokyo"`).
    pub title: String,
    /// Primary answer value (e.g. `"4"` or `"22°C Partly Cloudy"`).
    pub value: String,
    /// Supporting explanation or excerpt.
    pub detail: String,
    /// Optional source attribution label.
    pub source_name: Option<String>,
    /// Optional unwrapped source URL.
    pub source_url: Option<String>,
}

/// Spelling correction variant offered by the search engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpellingKind {
    /// Engine offers an optional `"Did you mean: ..."` link.
    DidYouMean,
    /// Engine automatically corrected and says `"Showing results for: ..."`.
    ShowingResultsFor,
}

/// Spelling suggestion extracted from the SERP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpellingCorrection {
    /// Suggested or corrected query text.
    pub corrected_query: String,
    /// User's original query text.
    pub original_query: String,
    /// Whether results already reflect the correction or offer a link.
    pub kind: SpellingKind,
}

/// A top-stories / news card extracted from the SERP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsCard {
    /// Article headline.
    pub title: String,
    /// Unwrapped article URL.
    pub url: String,
    /// Publisher name.
    pub source: String,
    /// Relative age string (e.g., `"2 hours ago"`).
    pub age: Option<String>,
    /// Optional short excerpt.
    pub snippet: String,
}

/// Extraction telemetry and parser diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SerpParseDiagnostics {
    /// Raw response body size in bytes.
    pub raw_bytes: usize,
    /// Total DOM nodes scanned (0 for RSS/JSON).
    pub nodes_scanned: usize,
    /// Number of candidate result containers inspected.
    pub candidate_blocks: usize,
    /// Number of ad/sponsored blocks skipped.
    pub rejected_ads: usize,
    /// Number of links rejected as internal/invalid/unsafe.
    pub rejected_invalid_urls: usize,
    /// Specific extractor variant that produced the document.
    pub parser_variant: String,
}

/// Complete structured representation of a parsed Search Engine Results Page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerpDocument {
    /// Search query string.
    pub query: String,
    /// Provider originally requested by the user.
    pub requested_provider: SearchProvider,
    /// Specific endpoint step that answered the query.
    pub resolved_via: SearchResolutionStep,
    /// Honest provider that actually generated the index results.
    pub attribution_provider: SearchProvider,
    /// Extracted organic search results.
    pub results: Vec<SerpResultItem>,
    /// Extracted Knowledge Panel, if any.
    pub knowledge_panel: Option<KnowledgePanel>,
    /// Extracted Instant Answer / Featured Snippet, if any.
    pub instant_answer: Option<InstantAnswer>,
    /// Extracted spelling suggestion, if any.
    pub spelling_correction: Option<SpellingCorrection>,
    /// Related search queries.
    pub related_queries: Vec<String>,
    /// Extracted news cards.
    pub news_results: Vec<NewsCard>,
    /// Optional result count string (e.g., `"About 1,420,000 results"`).
    pub total_results_hint: Option<String>,
    /// Optional pagination hint or next-page query/cursor.
    pub next_page_hint: Option<String>,
    /// Extraction diagnostics.
    pub diagnostics: SerpParseDiagnostics,
}

impl SerpDocument {
    /// Returns `true` if this SERP contains at least one organic result,
    /// knowledge panel, instant answer, or news card.
    pub fn is_usable(&self) -> bool {
        !self.results.is_empty()
            || self.knowledge_panel.is_some()
            || self.instant_answer.is_some()
            || !self.news_results.is_empty()
    }
}

/// Dedicated per-engine SERP extractor dispatching across HTML, XML/RSS, and JSON.
pub struct SerpParser;

impl SerpParser {
    /// Parses a raw HTTP response body for a [`SearchQuery`] and [`SearchResolutionStep`].
    pub fn parse_for_step(
        query: &SearchQuery,
        step: SearchResolutionStep,
        raw_body: &str,
    ) -> Result<SerpDocument, SearchError> {
        Self::parse_raw(
            query.provider,
            &query.effective_query(),
            step,
            raw_body,
        )
    }

    /// Parses a raw SERP payload given the requested provider, query string, and step.
    pub fn parse_raw(
        requested_provider: SearchProvider,
        query_text: &str,
        step: SearchResolutionStep,
        raw_body: &str,
    ) -> Result<SerpDocument, SearchError> {
        let attribution = step.serving_provider();
        if !requested_provider.permits_attribution(attribution) {
            return Err(SearchError::ParseError(format!(
                "provider invariant violation: {requested_provider} cannot attribute results to {attribution}"
            )));
        }

        let mut doc = match step {
            SearchResolutionStep::GoogleDirect | SearchResolutionStep::GoogleMobileHtml => {
                extract_google_serp(requested_provider, query_text, step, raw_body)
            }
            SearchResolutionStep::GoogleCustomSearchApi => {
                parse_google_custom_search_json(query_text, raw_body)?
            }
            SearchResolutionStep::StartpageSyndicated
            | SearchResolutionStep::StartpageDirectHtml
            | SearchResolutionStep::StartpageLiteSearch => {
                extract_startpage_serp(requested_provider, query_text, step, raw_body)
            }
            SearchResolutionStep::BraveDirectHtml | SearchResolutionStep::BraveAndroidHtml => {
                extract_brave_serp(requested_provider, query_text, step, raw_body)
            }
            SearchResolutionStep::BraveSuggestApi => {
                extract_brave_suggest_json(requested_provider, query_text, step, raw_body)?
            }
            SearchResolutionStep::BingDirectHtml => {
                extract_bing_serp(requested_provider, query_text, step, raw_body)
            }
            SearchResolutionStep::BingRssXml => {
                extract_bing_rss(requested_provider, query_text, step, raw_body)?
            }
            SearchResolutionStep::DuckDuckGoHtml | SearchResolutionStep::DuckDuckGoLite => {
                extract_duckduckgo_serp(requested_provider, query_text, step, raw_body)
            }
            SearchResolutionStep::EcosiaDirectHtml | SearchResolutionStep::EcosiaMobileHtml => {
                extract_ecosia_serp(requested_provider, query_text, step, raw_body)
            }
        };

        finalize_serp_document(&mut doc);
        Ok(doc)
    }
}

fn new_empty_serp(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    raw_bytes: usize,
    variant: &str,
) -> SerpDocument {
    SerpDocument {
        query: query.to_string(),
        requested_provider,
        resolved_via: step,
        attribution_provider: step.serving_provider(),
        results: Vec::new(),
        knowledge_panel: None,
        instant_answer: None,
        spelling_correction: None,
        related_queries: Vec::new(),
        news_results: Vec::new(),
        total_results_hint: None,
        next_page_hint: None,
        diagnostics: SerpParseDiagnostics {
            raw_bytes,
            nodes_scanned: 0,
            candidate_blocks: 0,
            rejected_ads: 0,
            rejected_invalid_urls: 0,
            parser_variant: variant.to_string(),
        },
    }
}

fn finalize_serp_document(doc: &mut SerpDocument) {
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut clean_results: Vec<SerpResultItem> = Vec::with_capacity(doc.results.len());

    for mut item in doc.results.drain(..) {
        item.title = normalize_whitespace(&item.title);
        item.snippet = normalize_whitespace(&item.snippet);
        if item.title.is_empty() || !is_safe_http_url(&item.url) {
            doc.diagnostics.rejected_invalid_urls += 1;
            continue;
        }
        let dedup_key = canonical_dedup_key(&item.url);
        if !seen_urls.insert(dedup_key) {
            continue;
        }
        if item.published_date.is_none()
            && let Some((date, rest)) = split_leading_date_prefix(&item.snippet)
        {
            item.published_date = Some(date);
            item.snippet = rest;
        }
        if item.display_url.is_empty() {
            item.display_url = format_display_breadcrumb(&item.url);
        }
        if item.favicon_host.is_empty() {
            item.favicon_host = extract_favicon_host(&item.url);
        }
        item.rank = clean_results.len() + 1;
        clean_results.push(item);
    }
    doc.results = clean_results;

    // Deduplicate related queries while preserving order and excluding the query itself
    let query_lower = doc.query.trim().to_ascii_lowercase();
    let mut seen_related: HashSet<String> = HashSet::new();
    doc.related_queries.retain(|rq| {
        let norm = normalize_whitespace(rq);
        let lower = norm.to_ascii_lowercase();
        !lower.is_empty() && lower != query_lower && seen_related.insert(lower)
    });
}

fn canonical_dedup_key(url: &str) -> String {
    let trimmed = url.trim();
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    without_frag.trim_end_matches('/').to_ascii_lowercase()
}

fn split_leading_date_prefix(snippet: &str) -> Option<(String, String)> {
    for sep in [" — ", " - ", " · "] {
        if let Some((prefix, rest)) = snippet.split_once(sep) {
            let p = prefix.trim();
            if p.len() >= 5
                && p.len() <= 24
                && p.chars().any(|c| c.is_ascii_digit())
                && !rest.trim().is_empty()
                && looks_like_date_label(p)
            {
                return Some((p.to_string(), rest.trim().to_string()));
            }
        }
    }
    None
}

fn looks_like_date_label(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    months.iter().any(|m| lower.contains(m))
        || lower.contains("ago")
        || lower.contains("yesterday")
        || (s.len() == 10 && s.chars().filter(|&c| c == '-').count() == 2)
}

// ----------------------------------------------------------------------------
// 10.1 GOOGLE HTML / MOBILE (`gbv=1`) SERP EXTRACTOR
// ----------------------------------------------------------------------------

fn extract_google_serp(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    html_raw: &str,
) -> SerpDocument {
    let html = HtmlDocument::parse(html_raw);
    let variant = if step == SearchResolutionStep::GoogleMobileHtml {
        "google-mobile-gbv1"
    } else {
        "google-chrome-html"
    };
    let mut serp = new_empty_serp(requested_provider, query, step, html_raw.len(), variant);
    serp.diagnostics.nodes_scanned = html.node_count();

    if let Some(stats_id) = html.select_first("#result-stats") {
        let stats = html.inner_text(stats_id);
        if !stats.is_empty() {
            serp.total_results_hint = Some(stats);
        }
    }

    // Spelling correction
    extract_google_spelling(&html, query, &mut serp);

    // Instant answer (Calculator, Weather, Dictionary, Featured Snippet)
    extract_google_instant_answer(&html, &mut serp);

    // Knowledge Panel
    extract_google_knowledge_panel(&html, &mut serp);

    // News cards
    extract_google_news_cards(&html, &mut serp);

    // Organic results: try modern desktop/mobile containers first, then gbv=1 containers
    let mut candidates =
        html.select("div.tF2Cxc, div.MjjYud > div.g, div.g, div.N54PNb, div[data-text-ad], div.uEierd");
    if candidates.is_empty() {
        candidates = html.select("div.ZINbbc");
    }

    for cid in candidates {
        serp.diagnostics.candidate_blocks += 1;

        if is_google_ad_node(&html, cid) {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }

        // Avoid extracting inner nested `div.g` inside a featured snippet or FAQ accordion
        if html.closest(cid, "#tads, #bottomads, #tadsb, div.related-question-pair").is_some() {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }

        if let Some(item) = extract_google_result_block(&html, cid, &mut serp.diagnostics) {
            serp.results.push(item);
        }
    }

    // Fallback sweep for gbv=1 or stripped mobile HTML where `div.kCrYT > a[href^="/url?"]` appears
    if serp.results.is_empty() {
        let anchors = html.select("div.kCrYT > a[href^='/url?'], a[jsname='UWckNb']");
        for aid in anchors {
            serp.diagnostics.candidate_blocks += 1;
            if is_google_ad_node(&html, aid) {
                serp.diagnostics.rejected_ads += 1;
                continue;
            }
            let Some(href) = html.node(aid).and_then(|n| n.attr("href")) else {
                continue;
            };
            let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::Google) else {
                serp.diagnostics.rejected_invalid_urls += 1;
                continue;
            };
            if unwrapped.is_ad_tracker {
                serp.diagnostics.rejected_ads += 1;
                continue;
            }
            let title = html
                .select_first_within(aid, "h3, div.vvjwJb, span.CVA68e")
                .map(|id| html.inner_text(id))
                .unwrap_or_else(|| html.inner_text(aid));
            if title.is_empty() {
                continue;
            }
            let container = html
                .closest(aid, "div.ZINbbc, div.g, div.MjjYud, div.ezO2md")
                .unwrap_or(aid);
            let snippet = extract_google_snippet_from_container(&html, container);
            let display_url = html
                .select_first_within(container, "cite, div.UPmit, span.qXLe6d")
                .map(|id| html.inner_text(id))
                .unwrap_or_default();

            serp.results.push(SerpResultItem {
                rank: 0,
                title,
                url: unwrapped.url,
                display_url,
                snippet,
                published_date: None,
                sitelinks: Vec::new(),
                favicon_host: String::new(),
                is_amp: unwrapped.is_amp,
            });
        }
    }

    // Related queries
    for rid in html.select("div.s75CSd, a.k8XOCe, div.AJLU2, a.B1uW2d, p.nVcaUb a") {
        let text = html.inner_text(rid);
        if !text.is_empty() && text.len() <= 100 {
            serp.related_queries.push(text);
        }
    }

    // Next page hint
    if let Some(next_id) = html.select_first("a#pnnext, a[aria-label='Next page']")
        && let Some(href) = html.node(next_id).and_then(|n| n.attr("href"))
    {
        serp.next_page_hint = Some(href.to_string());
    }

    serp
}

fn is_google_ad_node(html: &HtmlDocument, node_id: usize) -> bool {
    if html
        .node(node_id)
        .is_some_and(|n| n.has_attr("data-text-ad") || n.has_class("uEierd"))
    {
        return true;
    }
    if html
        .select_first_within(node_id, "span.U3A9Ac, span.qV8iec, a[href*='/aclk']")
        .is_some()
    {
        return true;
    }
    html.closest(node_id, "#tads, #bottomads, #tadsb, div[data-text-ad]")
        .is_some()
}

fn extract_google_result_block(
    html: &HtmlDocument,
    cid: usize,
    diag: &mut SerpParseDiagnostics,
) -> Option<SerpResultItem> {
    let anchor_id = html.select_first_within(
        cid,
        "div.yuRUbf a[href], div.kCrYT > a[href], a[jsname='UWckNb'], h3 a[href], a[href]",
    )?;
    let href = html.node(anchor_id)?.attr("href")?;
    let unwrapped = match unwrap_tracking_url(href, SearchProvider::Google) {
        Some(u) => u,
        None => {
            diag.rejected_invalid_urls += 1;
            return None;
        }
    };
    if unwrapped.is_ad_tracker {
        diag.rejected_ads += 1;
        return None;
    }

    let title = html
        .select_first_within(cid, "h3.LC20lb, h3, div.vvjwJb, span.CVA68e, div.BNeawe.vvjwJb")
        .map(|id| html.inner_text(id))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| html.inner_text(anchor_id));
    if title.is_empty() {
        return None;
    }

    let display_url = html
        .select_first_within(cid, "cite.tjvcx, cite, div.UPmit, span.VuuXrf")
        .map(|id| html.inner_text_excluding(id, "span[aria-hidden='true']"))
        .unwrap_or_default();

    let snippet = extract_google_snippet_from_container(html, cid);

    let published_date = html
        .select_first_within(cid, "span.LEwnzc, span.MUxGbd.wuQ4Ob, span.r0bn4c.rQMQod")
        .map(|id| html.inner_text(id))
        .filter(|s| !s.is_empty() && s.len() <= 32 && looks_like_date_label(s));

    let sitelinks = extract_google_sitelinks(html, cid, &unwrapped.url);

    Some(SerpResultItem {
        rank: 0,
        title,
        url: unwrapped.url,
        display_url,
        snippet,
        published_date,
        sitelinks,
        favicon_host: String::new(),
        is_amp: unwrapped.is_amp,
    })
}

fn extract_google_snippet_from_container(html: &HtmlDocument, cid: usize) -> String {
    for sel in [
        "div.VwiC3b",
        "span.aCOpRe",
        "div.IsZvec",
        "div.BNeawe.s3v9rd",
        "div.s3v9rd",
        "div[data-sncf]",
        "span.st",
    ] {
        if let Some(sid) = html.select_first_within(cid, sel) {
            let txt = html.inner_text_excluding(sid, "div.LEwnzc, span.f");
            if !txt.is_empty() {
                return txt;
            }
        }
    }
    String::new()
}

fn extract_google_sitelinks(
    html: &HtmlDocument,
    cid: usize,
    parent_url: &str,
) -> Vec<Sitelink> {
    let mut sitelinks = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(canonical_dedup_key(parent_url));

    for aid in html.select_within(
        cid,
        "table.jmjoTe a[href], div.usJj9c a[href], div.HiHjCd a[href], div.sld a[href]",
    ) {
        let Some(href) = html.node(aid).and_then(|n| n.attr("href")) else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::Google) else {
            continue;
        };
        if unwrapped.is_ad_tracker {
            continue;
        }
        let key = canonical_dedup_key(&unwrapped.url);
        if !seen.insert(key) {
            continue;
        }
        let title = html.inner_text(aid);
        if title.is_empty() {
            continue;
        }
        let snippet = html
            .closest(aid, "td, div.usJj9c")
            .and_then(|box_id| html.select_first_within(box_id, "div.st, div.zz3gNc"))
            .map(|sid| html.inner_text(sid))
            .unwrap_or_default();
        sitelinks.push(Sitelink {
            title,
            url: unwrapped.url,
            snippet,
        });
        if sitelinks.len() >= 6 {
            break;
        }
    }
    sitelinks
}

fn extract_google_spelling(html: &HtmlDocument, original_query: &str, serp: &mut SerpDocument) {
    if let Some(corr_id) = html.select_first("p.gqLncc a.gL9Hy, a#fprsl, a.gL9Hy") {
        let corrected = html.inner_text(corr_id);
        if !corrected.is_empty() && !corrected.eq_ignore_ascii_case(original_query.trim()) {
            let is_showing = html
                .select_first("span.gL9Hy")
                .is_some_and(|sid| html.inner_text(sid).to_ascii_lowercase().contains("showing"));
            serp.spelling_correction = Some(SpellingCorrection {
                corrected_query: corrected,
                original_query: original_query.to_string(),
                kind: if is_showing {
                    SpellingKind::ShowingResultsFor
                } else {
                    SpellingKind::DidYouMean
                },
            });
        }
    }
}

fn extract_google_instant_answer(html: &HtmlDocument, serp: &mut SerpDocument) {
    // 1. Calculator
    if let Some(calc_val_id) = html.select_first("#cwos, span.qv3Wpe") {
        let val = html.inner_text(calc_val_id);
        if !val.is_empty() {
            let expr = html
                .select_first("span.vUGUtc")
                .map(|id| html.inner_text(id))
                .unwrap_or_else(|| serp.query.clone());
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::Calculator,
                title: expr,
                value: val,
                detail: String::new(),
                source_name: Some("Google Calculator".into()),
                source_url: None,
            });
            return;
        }
    }

    // 2. Weather
    if let Some(temp_id) = html.select_first("#wob_tm") {
        let temp = html.inner_text(temp_id);
        if !temp.is_empty() {
            let loc = html
                .select_first("#wob_loc")
                .map(|id| html.inner_text(id))
                .unwrap_or_else(|| "Weather".into());
            let cond = html
                .select_first("#wob_dc")
                .map(|id| html.inner_text(id))
                .unwrap_or_default();
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::Weather,
                title: loc,
                value: format!("{temp}°"),
                detail: cond,
                source_name: Some("Weather".into()),
                source_url: None,
            });
            return;
        }
    }

    // 3. Dictionary
    if let Some(dfn_id) = html.select_first("div[data-dobid='dfn']") {
        let def = html.inner_text(dfn_id);
        if !def.is_empty() {
            let headword = html
                .select_first("span[data-dobid='hdw']")
                .map(|id| html.inner_text(id))
                .unwrap_or_else(|| serp.query.clone());
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::Dictionary,
                title: headword,
                value: def,
                detail: String::new(),
                source_name: Some("Dictionary".into()),
                source_url: None,
            });
            return;
        }
    }

    // 4. Featured Snippet
    if let Some(fs_id) = html.select_first("div.xpdopen")
        && let Some(text_id) = html.select_first_within(fs_id, "div.IZ6rdc, span.hgKElc, div.LGOjhe")
    {
        let snippet_text = html.inner_text(text_id);
        if !snippet_text.is_empty() {
            let src_link = html.select_first_within(fs_id, "div.yuRUbf a[href], a[href]");
            let (src_title, src_url) = src_link
                .and_then(|aid| {
                    let href = html.node(aid)?.attr("href")?;
                    let u = unwrap_tracking_url(href, SearchProvider::Google)?;
                    let t = html
                        .select_first_within(fs_id, "h3")
                        .map(|h| html.inner_text(h))
                        .unwrap_or_else(|| html.inner_text(aid));
                    Some((t, u.url))
                })
                .map_or((None, None), |(t, u)| (Some(t), Some(u)));
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::DirectAnswer,
                title: src_title.clone().unwrap_or_else(|| "Featured Snippet".into()),
                value: snippet_text,
                detail: String::new(),
                source_name: src_title,
                source_url: src_url,
            });
        }
    }
}

fn extract_google_knowledge_panel(html: &HtmlDocument, serp: &mut SerpDocument) {
    let Some(kp_id) = html.select_first("div.kp-wholepage, div.osrp-blk") else {
        return;
    };
    let title = html
        .select_first_within(kp_id, "div[data-attrid='title'], h2[data-attrid='title'], div.SPZz6b h2")
        .map(|id| html.inner_text(id))
        .unwrap_or_default();
    if title.is_empty() {
        return;
    }
    let subtitle = html
        .select_first_within(kp_id, "div[data-attrid='subtitle'], div.wwUB2c")
        .map(|id| html.inner_text(id))
        .filter(|s| !s.is_empty());
    let description = html
        .select_first_within(kp_id, "div[data-attrid='description'] span, div.kno-rdesc span")
        .map(|id| html.inner_text(id))
        .unwrap_or_default();
    let (source_name, source_url) = html
        .select_first_within(kp_id, "div.kno-rdesc a[href], a.ruTcId[href]")
        .and_then(|aid| {
            let href = html.node(aid)?.attr("href")?;
            let u = unwrap_tracking_url(href, SearchProvider::Google)?;
            Some((Some(html.inner_text(aid)), Some(u.url)))
        })
        .unwrap_or((None, None));

    let mut facts = Vec::new();
    for row_id in html.select_within(kp_id, "div.rVusze, div[data-attrid^='kc:/']") {
        let label = html
            .select_first_within(row_id, "span.w8qArf")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let val = html
            .select_first_within(row_id, "span.LrzXr")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let clean_label = label.trim_end_matches(':').trim().to_string();
        if !clean_label.is_empty() && !val.is_empty() {
            facts.push((clean_label, val));
        }
    }

    serp.knowledge_panel = Some(KnowledgePanel {
        title,
        subtitle,
        description,
        source_name,
        source_url,
        image_url: None,
        facts,
    });
}

fn extract_google_news_cards(html: &HtmlDocument, serp: &mut SerpDocument) {
    for card_id in html.select("div.SoaBEf, div.WlydOe") {
        let Some(anchor) = html.select_first_within(card_id, "a[href]") else {
            continue;
        };
        let Some(href) = html.node(anchor).and_then(|n| n.attr("href")) else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::Google) else {
            continue;
        };
        let title = html
            .select_first_within(card_id, "div.n0jPhd, div[role='heading']")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| html.inner_text(anchor));
        if title.is_empty() {
            continue;
        }
        let source = html
            .select_first_within(card_id, "div.CEMjEf span, div.MgUUmf span")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| extract_favicon_host(&unwrapped.url));
        let age = html
            .select_first_within(card_id, "div.OSrXXb span")
            .map(|id| html.inner_text(id))
            .filter(|s| !s.is_empty());
        let snippet = html
            .select_first_within(card_id, "div.GI74Re")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();

        serp.news_results.push(NewsCard {
            title,
            url: unwrapped.url,
            source,
            age,
            snippet,
        });
    }
}

// ----------------------------------------------------------------------------
// 10.2 STARTPAGE HTML EXTRACTOR (DIRECT & GOOGLE-SYNDICATED)
// ----------------------------------------------------------------------------

fn extract_startpage_serp(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    html_raw: &str,
) -> SerpDocument {
    let html = HtmlDocument::parse(html_raw);
    let variant = if step == SearchResolutionStep::StartpageSyndicated {
        "startpage-google-syndicated"
    } else {
        "startpage-html"
    };
    let mut serp = new_empty_serp(requested_provider, query, step, html_raw.len(), variant);
    serp.diagnostics.nodes_scanned = html.node_count();

    if let Some(corr_id) = html.select_first("div.did-you-mean a, span.spellcheck a") {
        let corrected = html.inner_text(corr_id);
        if !corrected.is_empty() && !corrected.eq_ignore_ascii_case(query.trim()) {
            serp.spelling_correction = Some(SpellingCorrection {
                corrected_query: corrected,
                original_query: query.to_string(),
                kind: SpellingKind::DidYouMean,
            });
        }
    }

    if let Some(ia_id) = html.select_first("div.ia-container, div.instant-answer") {
        let title = html
            .select_first_within(ia_id, "h2, h3, .ia-title")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| "Answer".into());
        let value = html
            .select_first_within(ia_id, ".ia-answer, .ia-value, p")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| html.inner_text(ia_id));
        if !value.is_empty() {
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::DirectAnswer,
                title,
                value,
                detail: String::new(),
                source_name: Some("Startpage Instant Answer".into()),
                source_url: None,
            });
        }
    }

    if let Some(kp_id) = html.select_first("section.kp, div.kp-card") {
        let title = html
            .select_first_within(kp_id, ".kp-title, h2")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        if !title.is_empty() {
            let subtitle = html
                .select_first_within(kp_id, ".kp-subtitle")
                .map(|id| html.inner_text(id))
                .filter(|s| !s.is_empty());
            let description = html
                .select_first_within(kp_id, ".kp-description, p")
                .map(|id| html.inner_text(id))
                .unwrap_or_default();
            let mut facts = Vec::new();
            for row in html.select_within(kp_id, ".kp-fact, tr") {
                let k = html
                    .select_first_within(row, ".kp-fact-label, th")
                    .map(|id| html.inner_text(id))
                    .unwrap_or_default();
                let v = html
                    .select_first_within(row, ".kp-fact-value, td")
                    .map(|id| html.inner_text(id))
                    .unwrap_or_default();
                if !k.is_empty() && !v.is_empty() {
                    facts.push((k.trim_end_matches(':').to_string(), v));
                }
            }
            serp.knowledge_panel = Some(KnowledgePanel {
                title,
                subtitle,
                description,
                source_name: None,
                source_url: None,
                image_url: None,
                facts,
            });
        }
    }

    for cid in html.select("div.w-gl__result, div.result") {
        serp.diagnostics.candidate_blocks += 1;
        if html
            .node(cid)
            .is_some_and(|n| n.has_class("w-gl__result--ad") || n.attr("data-testid") == Some("ad"))
            || html.select_first_within(cid, "span.ad-label, span.w-gl__ad-badge").is_some()
        {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let Some(anchor_id) = html.select_first_within(
            cid,
            "a.w-gl__result-title[href], a.result-link[href], h3 a[href], a[href]",
        ) else {
            continue;
        };
        let Some(href) = html.node(anchor_id).and_then(|n| n.attr("href")) else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::Startpage) else {
            serp.diagnostics.rejected_invalid_urls += 1;
            continue;
        };
        if unwrapped.is_ad_tracker {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let title = html
            .select_first_within(cid, "a.w-gl__result-title h3, a.w-gl__result-title, h3")
            .map(|id| html.inner_text(id))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| html.inner_text(anchor_id));
        if title.is_empty() {
            continue;
        }
        let display_url = html
            .select_first_within(cid, "a.w-gl__result-url, div.w-gl__result-url-container, span.url")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let snippet = html
            .select_first_within(cid, "p.w-gl__description, p.description")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();

        serp.results.push(SerpResultItem {
            rank: 0,
            title,
            url: unwrapped.url,
            display_url,
            snippet,
            published_date: None,
            sitelinks: Vec::new(),
            favicon_host: String::new(),
            is_amp: unwrapped.is_amp,
        });
    }

    for rid in html.select("div.related-searches a, ul.related-searches a") {
        let txt = html.inner_text(rid);
        if !txt.is_empty() && txt.len() <= 100 {
            serp.related_queries.push(txt);
        }
    }

    serp
}

// ----------------------------------------------------------------------------
// 10.3 BRAVE SEARCH HTML + JSON HYDRATION + SUGGEST API EXTRACTOR
// ----------------------------------------------------------------------------

fn extract_brave_serp(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    html_raw: &str,
) -> SerpDocument {
    let html = HtmlDocument::parse(html_raw);
    let mut serp = new_empty_serp(
        requested_provider,
        query,
        step,
        html_raw.len(),
        "brave-html",
    );
    serp.diagnostics.nodes_scanned = html.node_count();

    // Spelling correction
    if let Some(corr_id) = html.select_first("div.altered-query a, span.spellcheck a, a.altered-query-link")
    {
        let corrected = html.inner_text(corr_id);
        if !corrected.is_empty() && !corrected.eq_ignore_ascii_case(query.trim()) {
            serp.spelling_correction = Some(SpellingCorrection {
                corrected_query: corrected,
                original_query: query.to_string(),
                kind: SpellingKind::ShowingResultsFor,
            });
        }
    }

    // Instant Answer / Calculator / Summarizer
    if let Some(calc_id) = html.select_first("div.widget-calculator .result, div.calculator-result")
    {
        let val = html.inner_text(calc_id);
        if !val.is_empty() {
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::Calculator,
                title: query.to_string(),
                value: val,
                detail: String::new(),
                source_name: Some("Brave Calculator".into()),
                source_url: None,
            });
        }
    } else if let Some(ans_id) = html.select_first("div#llm-summarizer, div.answer, div.rh-card") {
        let title = html
            .select_first_within(ans_id, "h2, h3, .answer-title")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| "Instant Answer".into());
        let val = html
            .select_first_within(ans_id, ".answer-text, .summary-text, p")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| html.inner_text(ans_id));
        if !val.is_empty() {
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::DirectAnswer,
                title,
                value: val,
                detail: String::new(),
                source_name: Some("Brave Search".into()),
                source_url: None,
            });
        }
    }

    // Infobox / Knowledge Panel
    if let Some(ib_id) = html.select_first("aside#infobox, div.infobox") {
        let title = html
            .select_first_within(ib_id, "h1, h2, .infobox-title, .infobox-header a")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        if !title.is_empty() {
            let subtitle = html
                .select_first_within(ib_id, ".infobox-subtitle, .subtype")
                .map(|id| html.inner_text(id))
                .filter(|s| !s.is_empty());
            let description = html
                .select_first_within(ib_id, ".infobox-description, .description, p")
                .map(|id| html.inner_text(id))
                .unwrap_or_default();
            let mut facts = Vec::new();
            for row in html.select_within(ib_id, "div.infobox-attr, tr") {
                let k = html
                    .select_first_within(row, ".attr-name, th")
                    .map(|id| html.inner_text(id))
                    .unwrap_or_default();
                let v = html
                    .select_first_within(row, ".attr-value, td")
                    .map(|id| html.inner_text(id))
                    .unwrap_or_default();
                if !k.is_empty() && !v.is_empty() {
                    facts.push((k.trim_end_matches(':').to_string(), v));
                }
            }
            serp.knowledge_panel = Some(KnowledgePanel {
                title,
                subtitle,
                description,
                source_name: Some("Brave Infobox".into()),
                source_url: None,
                image_url: None,
                facts,
            });
        }
    }

    // Organic result cards
    for cid in html.select("div.snippet[data-type='web'], div#results div.snippet, div.fdb") {
        serp.diagnostics.candidate_blocks += 1;
        if html
            .node(cid)
            .is_some_and(|n| n.attr("data-type") == Some("ad") || n.has_class("ad"))
            || html.select_first_within(cid, "span.ad-badge, span.t-ad").is_some()
        {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let Some(anchor_id) = html.select_first_within(
            cid,
            "a.heading-serpresult[href], a.result-header[href], a.l1[href], a[href]",
        ) else {
            continue;
        };
        let Some(href) = html.node(anchor_id).and_then(|n| n.attr("href")) else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::Brave) else {
            serp.diagnostics.rejected_invalid_urls += 1;
            continue;
        };
        if unwrapped.is_ad_tracker {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let title = html
            .select_first_within(cid, "div.snippet-title, div.title, span.snippet-title")
            .map(|id| html.inner_text(id))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| html.inner_text(anchor_id));
        if title.is_empty() {
            continue;
        }
        let display_url = html
            .select_first_within(cid, "cite.snippet-url, div.snippet-url, div.url")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let snippet = html
            .select_first_within(cid, "div.snippet-description, p.snippet-description, div.snippet-content")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();

        let mut sitelinks = Vec::new();
        for sid in html.select_within(cid, "div.sitelinks a[href], div.deep-links a[href]") {
            if let Some(shref) = html.node(sid).and_then(|n| n.attr("href"))
                && let Some(su) = unwrap_tracking_url(shref, SearchProvider::Brave)
            {
                let stitle = html.inner_text(sid);
                if !stitle.is_empty() {
                    sitelinks.push(Sitelink {
                        title: stitle,
                        url: su.url,
                        snippet: String::new(),
                    });
                }
            }
            if sitelinks.len() >= 6 {
                break;
            }
        }

        serp.results.push(SerpResultItem {
            rank: 0,
            title,
            url: unwrapped.url,
            display_url,
            snippet,
            published_date: None,
            sitelinks,
            favicon_host: String::new(),
            is_amp: unwrapped.is_amp,
        });
    }

    // Embedded Svelte/hydration JSON extraction if DOM selectors yielded zero results
    if serp.results.is_empty() {
        extract_brave_embedded_json(&html, &mut serp);
    }

    for rid in html.select("div.related-searches a, section.related-searches a") {
        let txt = html.inner_text(rid);
        if !txt.is_empty() && txt.len() <= 100 {
            serp.related_queries.push(txt);
        }
    }

    serp
}

fn extract_brave_embedded_json(html: &HtmlDocument, serp: &mut SerpDocument) {
    for script in html.script_texts() {
        for marker in ["\"results\":", "results:", "\"web\":"] {
            if let Some(val) = extract_json_after_marker(&script, marker) {
                collect_brave_json_items(&val, serp);
            }
        }
    }
}

fn collect_brave_json_items(val: &JsonValue, serp: &mut SerpDocument) {
    match val {
        JsonValue::Array(items) => {
            for item in items {
                collect_brave_json_items(item, serp);
            }
        }
        JsonValue::Object(entries) => {
            let url_opt = entries
                .iter()
                .find(|(k, _)| k == "url" || k == "link")
                .and_then(|(_, v)| v.as_str());
            let title_opt = entries
                .iter()
                .find(|(k, _)| k == "title")
                .and_then(|(_, v)| v.as_str());
            if let (Some(u), Some(t)) = (url_opt, title_opt)
                && let Some(unwrapped) = unwrap_tracking_url(u, SearchProvider::Brave)
            {
                let snippet = entries
                    .iter()
                    .find(|(k, _)| k == "description" || k == "snippet")
                    .and_then(|(_, v)| v.as_str())
                    .map(strip_html_tags)
                    .unwrap_or_default();
                serp.results.push(SerpResultItem {
                    rank: 0,
                    title: strip_html_tags(t),
                    url: unwrapped.url,
                    display_url: String::new(),
                    snippet,
                    published_date: None,
                    sitelinks: Vec::new(),
                    favicon_host: String::new(),
                    is_amp: unwrapped.is_amp,
                });
            }
            for (_, child) in entries {
                if matches!(child, JsonValue::Array(_) | JsonValue::Object(_)) {
                    collect_brave_json_items(child, serp);
                }
            }
        }
        _ => {}
    }
}

/// Parses Brave's rich suggest JSON endpoint (`["query", ["s1", ...]]` or object payload).
fn extract_brave_suggest_json(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    raw_json: &str,
) -> Result<SerpDocument, SearchError> {
    let val = parse_json(raw_json)?;
    let mut serp = new_empty_serp(
        requested_provider,
        query,
        step,
        raw_json.len(),
        "brave-suggest-json",
    );
    if let Some(arr) = val.as_array()
        && let Some(suggestions) = arr.get(1).and_then(|v| v.as_array())
    {
        for entry in suggestions {
            if let Some(s) = entry.as_str() {
                serp.related_queries.push(s.to_string());
            } else if let Some(obj) = entry.as_object() {
                if let Some(q_str) = obj
                    .iter()
                    .find(|(k, _)| k == "q")
                    .and_then(|(_, v)| v.as_str())
                {
                    serp.related_queries.push(q_str.to_string());
                }
                if let (Some(title), Some(url)) = (
                    obj.iter()
                        .find(|(k, _)| k == "title")
                        .and_then(|(_, v)| v.as_str()),
                    obj.iter()
                        .find(|(k, _)| k == "url")
                        .and_then(|(_, v)| v.as_str()),
                ) && let Some(unwrapped) = unwrap_tracking_url(url, SearchProvider::Brave)
                {
                    serp.results.push(SerpResultItem {
                        rank: 0,
                        title: strip_html_tags(title),
                        url: unwrapped.url,
                        display_url: String::new(),
                        snippet: obj
                            .iter()
                            .find(|(k, _)| k == "description")
                            .and_then(|(_, v)| v.as_str())
                            .map(strip_html_tags)
                            .unwrap_or_default(),
                        published_date: None,
                        sitelinks: Vec::new(),
                        favicon_host: String::new(),
                        is_amp: unwrapped.is_amp,
                    });
                }
            }
        }
    }
    Ok(serp)
}

// ----------------------------------------------------------------------------
// 10.4 BING HTML + RSS XML SERP EXTRACTOR
// ----------------------------------------------------------------------------

fn extract_bing_serp(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    html_raw: &str,
) -> SerpDocument {
    let html = HtmlDocument::parse(html_raw);
    let mut serp = new_empty_serp(
        requested_provider,
        query,
        step,
        html_raw.len(),
        "bing-html",
    );
    serp.diagnostics.nodes_scanned = html.node_count();

    if let Some(cnt_id) = html.select_first("span.sb_count") {
        let cnt = html.inner_text(cnt_id);
        if !cnt.is_empty() {
            serp.total_results_hint = Some(cnt);
        }
    }

    // Spelling
    if let Some(sp_id) = html.select_first("div#sp_requery a, div.b_rc_gb_sub a") {
        let corrected = html.inner_text(sp_id);
        if !corrected.is_empty() && !corrected.eq_ignore_ascii_case(query.trim()) {
            serp.spelling_correction = Some(SpellingCorrection {
                corrected_query: corrected,
                original_query: query.to_string(),
                kind: SpellingKind::ShowingResultsFor,
            });
        }
    }

    // Knowledge panel (`ol#b_context li.b_entityTP`)
    if let Some(kp_id) = html.select_first("ol#b_context li.b_entityTP, div.b_entityTP") {
        let title = html
            .select_first_within(kp_id, "div.b_entityTitle, h2")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        if !title.is_empty() {
            let subtitle = html
                .select_first_within(kp_id, "div.b_entitySubTitle")
                .map(|id| html.inner_text(id))
                .filter(|s| !s.is_empty());
            let description = html
                .select_first_within(kp_id, "div.b_lBottom span, p.b_paractl")
                .map(|id| html.inner_text(id))
                .unwrap_or_default();
            let mut facts = Vec::new();
            for row in html.select_within(kp_id, "div.b_factrow") {
                let txt = html.inner_text(row);
                if let Some((k, v)) = txt.split_once(':') {
                    let kk = k.trim().to_string();
                    let vv = v.trim().to_string();
                    if !kk.is_empty() && !vv.is_empty() {
                        facts.push((kk, vv));
                    }
                }
            }
            serp.knowledge_panel = Some(KnowledgePanel {
                title,
                subtitle,
                description,
                source_name: Some("Bing Knowledge".into()),
                source_url: None,
                image_url: None,
                facts,
            });
        }
    }

    // Instant answer (`li.b_ans`)
    if let Some(ans_id) = html.select_first("li.b_ans") {
        if let Some(calc_id) = html.select_first_within(ans_id, "div.rc_calc div.rc_vl, div#rc_tb") {
            let val = html.inner_text(calc_id);
            if !val.is_empty() {
                serp.instant_answer = Some(InstantAnswer {
                    kind: InstantAnswerKind::Calculator,
                    title: query.to_string(),
                    value: val,
                    detail: String::new(),
                    source_name: Some("Bing Calculator".into()),
                    source_url: None,
                });
            }
        } else if let Some(focus_id) = html.select_first_within(ans_id, "div.b_focusTextLarge, div.rwrl") {
            let val = html.inner_text(focus_id);
            if !val.is_empty() {
                serp.instant_answer = Some(InstantAnswer {
                    kind: InstantAnswerKind::DirectAnswer,
                    title: "Quick Answer".into(),
                    value: val,
                    detail: String::new(),
                    source_name: Some("Bing".into()),
                    source_url: None,
                });
            }
        }
    }

    // Organic results (`li.b_algo`, plus `li.b_ad` for ad rejection counting)
    for cid in html.select("ol#b_results li.b_algo, li.b_algo, li.b_ad") {
        serp.diagnostics.candidate_blocks += 1;
        if html
            .node(cid)
            .is_some_and(|n| n.has_class("b_ad") || n.has_class("b_adTop") || n.has_class("b_adBottom"))
            || html.closest(cid, "li.b_ad").is_some()
        {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let Some(anchor_id) =
            html.select_first_within(cid, "h2 a[href], div.b_algoheader a[href], a.tilk[href]")
        else {
            continue;
        };
        let Some(href) = html.node(anchor_id).and_then(|n| n.attr("href")) else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::Bing) else {
            serp.diagnostics.rejected_invalid_urls += 1;
            continue;
        };
        if unwrapped.is_ad_tracker {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let title = html
            .select_first_within(cid, "h2, div.b_algoheader a")
            .map(|id| html.inner_text(id))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| html.inner_text(anchor_id));
        if title.is_empty() {
            continue;
        }
        let display_url = html
            .select_first_within(cid, "div.b_attribution cite, cite")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let snippet = html
            .select_first_within(
                cid,
                "div.b_caption p, p.b_lineclamp2, p.b_lineclamp3, p.b_lineclamp4, div.b_snippet",
            )
            .map(|id| html.inner_text_excluding(id, "span.news_dt"))
            .unwrap_or_default();

        let mut sitelinks = Vec::new();
        for sid in html.select_within(cid, "div.b_deep a[href], ul.b_vList a[href]") {
            if let Some(shref) = html.node(sid).and_then(|n| n.attr("href"))
                && let Some(su) = unwrap_tracking_url(shref, SearchProvider::Bing)
            {
                let stitle = html.inner_text(sid);
                if !stitle.is_empty() {
                    sitelinks.push(Sitelink {
                        title: stitle,
                        url: su.url,
                        snippet: String::new(),
                    });
                }
            }
            if sitelinks.len() >= 6 {
                break;
            }
        }

        serp.results.push(SerpResultItem {
            rank: 0,
            title,
            url: unwrapped.url,
            display_url,
            snippet,
            published_date: None,
            sitelinks,
            favicon_host: String::new(),
            is_amp: unwrapped.is_amp,
        });
    }

    for rid in html.select("div.b_rs ul li a, li.b_ans div.b_rs a") {
        let txt = html.inner_text(rid);
        if !txt.is_empty() && txt.len() <= 100 {
            serp.related_queries.push(txt);
        }
    }

    serp
}

/// Dedicated Bing RSS 2.0 XML parser (`https://www.bing.com/search?q=...&format=rss`).
fn extract_bing_rss(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    xml_raw: &str,
) -> Result<SerpDocument, SearchError> {
    let root = parse_xml_document(xml_raw)?;
    let mut serp = new_empty_serp(
        requested_provider,
        query,
        step,
        xml_raw.len(),
        "bing-rss-xml",
    );
    let channel = root.child("channel").unwrap_or(&root);
    for item in channel.children_named("item") {
        serp.diagnostics.candidate_blocks += 1;
        let Some(title) = item.child_text("title") else {
            continue;
        };
        let Some(raw_link) = item.child_text("link") else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(&raw_link, SearchProvider::Bing) else {
            serp.diagnostics.rejected_invalid_urls += 1;
            continue;
        };
        let snippet = item
            .child_text("description")
            .map(|d| strip_html_tags(&d))
            .unwrap_or_default();
        let pub_date = item.child_text("pubdate");
        serp.results.push(SerpResultItem {
            rank: 0,
            title: strip_html_tags(&title),
            url: unwrapped.url,
            display_url: String::new(),
            snippet,
            published_date: pub_date,
            sitelinks: Vec::new(),
            favicon_host: String::new(),
            is_amp: unwrapped.is_amp,
        });
    }
    Ok(serp)
}

// ----------------------------------------------------------------------------
// 10.5 DUCKDUCKGO HTML & LITE EXTRACTOR
// ----------------------------------------------------------------------------

fn extract_duckduckgo_serp(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    html_raw: &str,
) -> SerpDocument {
    let html = HtmlDocument::parse(html_raw);
    let variant = if step == SearchResolutionStep::DuckDuckGoLite {
        "duckduckgo-lite"
    } else {
        "duckduckgo-html"
    };
    let mut serp = new_empty_serp(requested_provider, query, step, html_raw.len(), variant);
    serp.diagnostics.nodes_scanned = html.node_count();

    // Spelling suggestion
    if let Some(dym) = html.select_first("div.msg__didyoumean a, span.did_you_mean a") {
        let corrected = html.inner_text(dym);
        if !corrected.is_empty() && !corrected.eq_ignore_ascii_case(query.trim()) {
            serp.spelling_correction = Some(SpellingCorrection {
                corrected_query: corrected,
                original_query: query.to_string(),
                kind: SpellingKind::DidYouMean,
            });
        }
    }

    // Zero-click instant answer
    if let Some(zci) = html.select_first("div.zci-wrapper") {
        let title = html
            .select_first_within(zci, "h1.zci__heading, a.zci__heading")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| "Instant Answer".into());
        let body = html
            .select_first_within(zci, "div.zci__result, div.zci__body")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let src_url = html
            .select_first_within(zci, "a.zci__more-at[href]")
            .and_then(|id| html.node(id)?.attr("href"))
            .and_then(|h| unwrap_tracking_url(h, SearchProvider::DuckDuckGo))
            .map(|u| u.url);
        if !body.is_empty() {
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::WikiSummary,
                title,
                value: body,
                detail: String::new(),
                source_name: Some("DuckDuckGo Instant Answer".into()),
                source_url: src_url,
            });
        }
    }

    // Standard html.duckduckgo.com results
    let containers = html.select("div.result.results_links, div.web-result, div.result");
    for cid in containers {
        serp.diagnostics.candidate_blocks += 1;
        if html
            .node(cid)
            .is_some_and(|n| n.has_class("result--ad") || n.has_class("result--no-result"))
            || html.select_first_within(cid, "span.badge--ad, a.badge--ad").is_some()
        {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let Some(anchor_id) = html.select_first_within(cid, "a.result__a[href], h2 a[href]") else {
            continue;
        };
        let Some(href) = html.node(anchor_id).and_then(|n| n.attr("href")) else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::DuckDuckGo) else {
            serp.diagnostics.rejected_invalid_urls += 1;
            continue;
        };
        if unwrapped.is_ad_tracker {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let title = html.inner_text(anchor_id);
        if title.is_empty() {
            continue;
        }
        let display_url = html
            .select_first_within(cid, "a.result__url, span.result__url")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let snippet = html
            .select_first_within(cid, "a.result__snippet, div.result__snippet")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();

        serp.results.push(SerpResultItem {
            rank: 0,
            title,
            url: unwrapped.url,
            display_url,
            snippet,
            published_date: None,
            sitelinks: Vec::new(),
            favicon_host: String::new(),
            is_amp: unwrapped.is_amp,
        });
    }

    // DuckDuckGo Lite (`lite.duckduckgo.com`) table-based fallback
    if serp.results.is_empty() {
        let lite_links = html.select("a.result-link[href]");
        let lite_snippets = html.select("td.result-snippet");
        let lite_urls = html.select("span.link-text");

        for (idx, aid) in lite_links.iter().enumerate() {
            serp.diagnostics.candidate_blocks += 1;
            let Some(href) = html.node(*aid).and_then(|n| n.attr("href")) else {
                continue;
            };
            let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::DuckDuckGo) else {
                serp.diagnostics.rejected_invalid_urls += 1;
                continue;
            };
            if unwrapped.is_ad_tracker {
                serp.diagnostics.rejected_ads += 1;
                continue;
            }
            let title = html.inner_text(*aid);
            if title.is_empty() {
                continue;
            }
            let snippet = lite_snippets
                .get(idx)
                .map(|&sid| html.inner_text(sid))
                .unwrap_or_default();
            let display_url = lite_urls
                .get(idx)
                .map(|&uid| html.inner_text(uid))
                .unwrap_or_default();
            serp.results.push(SerpResultItem {
                rank: 0,
                title,
                url: unwrapped.url,
                display_url,
                snippet,
                published_date: None,
                sitelinks: Vec::new(),
                favicon_host: String::new(),
                is_amp: unwrapped.is_amp,
            });
        }
    }

    for rid in html.select("div.related-searches a") {
        let txt = html.inner_text(rid);
        if !txt.is_empty() && txt.len() <= 100 {
            serp.related_queries.push(txt);
        }
    }

    serp
}

// ----------------------------------------------------------------------------
// 10.6 ECOSIA HTML + SSR JSON EXTRACTOR
// ----------------------------------------------------------------------------

fn extract_ecosia_serp(
    requested_provider: SearchProvider,
    query: &str,
    step: SearchResolutionStep,
    html_raw: &str,
) -> SerpDocument {
    let html = HtmlDocument::parse(html_raw);
    let mut serp = new_empty_serp(
        requested_provider,
        query,
        step,
        html_raw.len(),
        "ecosia-html",
    );
    serp.diagnostics.nodes_scanned = html.node_count();

    if let Some(sp_id) = html.select_first("div[data-test-id='spellcheck'] a, div.spellcheck a") {
        let corrected = html.inner_text(sp_id);
        if !corrected.is_empty() && !corrected.eq_ignore_ascii_case(query.trim()) {
            serp.spelling_correction = Some(SpellingCorrection {
                corrected_query: corrected,
                original_query: query.to_string(),
                kind: SpellingKind::DidYouMean,
            });
        }
    }

    if let Some(ia_id) = html.select_first("div[data-test-id='instant-answer'], div.instant-answer")
    {
        let title = html
            .select_first_within(ia_id, "h2, h3, .instant-answer__title")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| "Answer".into());
        let val = html
            .select_first_within(ia_id, ".instant-answer__body, p")
            .map(|id| html.inner_text(id))
            .unwrap_or_else(|| html.inner_text(ia_id));
        if !val.is_empty() {
            serp.instant_answer = Some(InstantAnswer {
                kind: InstantAnswerKind::DirectAnswer,
                title,
                value: val,
                detail: String::new(),
                source_name: Some("Ecosia".into()),
                source_url: None,
            });
        }
    }

    for cid in html.select(
        "div[data-test-id='mainline-result-web'], div[data-test-id='mainline-result-ad'], article.result, div.result",
    ) {
        serp.diagnostics.candidate_blocks += 1;
        if html
            .node(cid)
            .is_some_and(|n| {
                n.has_class("result--ad") || n.attr("data-test-id") == Some("mainline-result-ad")
            })
            || html
                .select_first_within(cid, "span[data-test-id='ad-badge'], span.result__ad")
                .is_some()
        {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let Some(anchor_id) = html.select_first_within(
            cid,
            "a[data-test-id='result-link'][href], div.result__title a[href], a.result__link[href], h2 a[href], a[href]",
        ) else {
            continue;
        };
        let Some(href) = html.node(anchor_id).and_then(|n| n.attr("href")) else {
            continue;
        };
        let Some(unwrapped) = unwrap_tracking_url(href, SearchProvider::Ecosia) else {
            serp.diagnostics.rejected_invalid_urls += 1;
            continue;
        };
        if unwrapped.is_ad_tracker {
            serp.diagnostics.rejected_ads += 1;
            continue;
        }
        let title = html
            .select_first_within(cid, "h2, div.result__title, a[data-test-id='result-link']")
            .map(|id| html.inner_text(id))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| html.inner_text(anchor_id));
        if title.is_empty() {
            continue;
        }
        let display_url = html
            .select_first_within(cid, "span.result__url, div.result__url, cite")
            .map(|id| html.inner_text(id))
            .unwrap_or_default();
        let snippet = html
            .select_first_within(
                cid,
                "p.result__snippet, div.result__body p, div[data-test-id='result-description']",
            )
            .map(|id| html.inner_text(id))
            .unwrap_or_default();

        serp.results.push(SerpResultItem {
            rank: 0,
            title,
            url: unwrapped.url,
            display_url,
            snippet,
            published_date: None,
            sitelinks: Vec::new(),
            favicon_host: String::new(),
            is_amp: unwrapped.is_amp,
        });
    }

    // Modern Ecosia SSR JSON hydration fallback (`<script id="__NEXT_DATA__">`)
    if serp.results.is_empty()
        && let Some(nd_id) = html.select_first("script#__NEXT_DATA__")
        && let Ok(json_val) = parse_json(&html.raw_text(nd_id))
    {
        collect_ecosia_json_items(&json_val, &mut serp);
    }

    for rid in html.select(
        "section.related-searches a, div[data-test-id='related-searches'] a",
    ) {
        let txt = html.inner_text(rid);
        if !txt.is_empty() && txt.len() <= 100 {
            serp.related_queries.push(txt);
        }
    }

    serp
}

fn collect_ecosia_json_items(val: &JsonValue, serp: &mut SerpDocument) {
    match val {
        JsonValue::Array(items) => {
            for item in items {
                collect_ecosia_json_items(item, serp);
            }
        }
        JsonValue::Object(entries) => {
            let url_opt = entries
                .iter()
                .find(|(k, _)| k == "url" || k == "trackingUrl")
                .and_then(|(_, v)| v.as_str());
            let title_opt = entries
                .iter()
                .find(|(k, _)| k == "title")
                .and_then(|(_, v)| v.as_str());
            let desc_opt = entries
                .iter()
                .find(|(k, _)| k == "description" || k == "snippet")
                .and_then(|(_, v)| v.as_str());
            if let (Some(u), Some(t), Some(d)) = (url_opt, title_opt, desc_opt)
                && let Some(unwrapped) = unwrap_tracking_url(u, SearchProvider::Ecosia)
            {
                serp.results.push(SerpResultItem {
                    rank: 0,
                    title: strip_html_tags(t),
                    url: unwrapped.url,
                    display_url: String::new(),
                    snippet: strip_html_tags(d),
                    published_date: None,
                    sitelinks: Vec::new(),
                    favicon_host: String::new(),
                    is_amp: unwrapped.is_amp,
                });
            }
            for (_, child) in entries {
                if matches!(child, JsonValue::Array(_) | JsonValue::Object(_)) {
                    collect_ecosia_json_items(child, serp);
                }
            }
        }
        _ => {}
    }
}

// ============================================================================
// SECTION 11: MOBILE-BOUNDED CHROME SERP HTML RENDERER (100VW LOCKED)
// ============================================================================

/// Color theme for rendered mobile SERP pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SerpRenderTheme {
    /// Clean light theme matching Chrome Mobile.
    #[default]
    Light,
    /// High-contrast dark theme.
    Dark,
    /// Adapts via `prefers-color-scheme: dark`.
    System,
}

/// Configuration for [`SerpHtmlRenderer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerpRenderOptions {
    /// Light, dark, or system theme.
    pub theme: SerpRenderTheme,
    /// Maximum organic results to render (0 = unlimited).
    pub max_results: usize,
    /// Whether to show the engine switcher bar on successful SERPs as well as error pages.
    pub show_switcher_on_success: bool,
    /// Whether to include compact extraction diagnostics in the footer.
    pub show_diagnostics_footer: bool,
    /// Current 1-based page number for pagination controls.
    pub current_page: u32,
}

impl Default for SerpRenderOptions {
    fn default() -> Self {
        Self {
            theme: SerpRenderTheme::Light,
            max_results: 30,
            show_switcher_on_success: false,
            show_diagnostics_footer: true,
            current_page: 1,
        }
    }
}

/// Renders structured [`SerpDocument`]s and engine-unavailable pages into clean,
/// mobile-first HTML5 strictly locked to `100vw` (`overflow-x: hidden`,
/// `overflow-wrap: anywhere`) so results never overflow left or right on phones.
#[derive(Debug, Clone, Default)]
pub struct SerpHtmlRenderer {
    /// Rendering options.
    pub options: SerpRenderOptions,
}

impl SerpHtmlRenderer {
    /// Creates a renderer with custom [`SerpRenderOptions`].
    pub fn new(options: SerpRenderOptions) -> Self {
        Self { options }
    }

    /// Renders a parsed [`SerpDocument`] into a complete mobile-bounded HTML5 page.
    pub fn render_serp(&self, doc: &SerpDocument) -> String {
        let mut html = String::with_capacity(16 * 1024);
        let page_title = format!(
            "{} - {}",
            doc.query,
            doc.attribution_provider.attribution_label()
        );
        self.push_document_head(&mut html, &page_title, doc.attribution_provider.accent_color());
        html.push_str("<body><div class=\"serp-shell\">");

        // Header + Search Bar + Honest Attribution
        self.push_header(
            &mut html,
            &doc.query,
            doc.requested_provider,
            doc.attribution_provider,
            Some(doc.resolved_via),
            doc.total_results_hint.as_deref(),
        );

        html.push_str("<main class=\"serp-main\">");

        // Honest notice if a syndicated fallback (e.g. Google -> Startpage) served the index
        if doc.requested_provider != doc.attribution_provider {
            html.push_str("<div class=\"notice-banner\" role=\"status\">");
            html.push_str("Showing <strong>");
            html.push_str(&escape_html(doc.attribution_provider.attribution_label()));
            html.push_str("</strong> results because direct ");
            html.push_str(&escape_html(doc.requested_provider.display_name()));
            html.push_str(" access returned a verification wall.");
            html.push_str("</div>");
        }

        // Spelling correction
        if let Some(ref spell) = doc.spelling_correction {
            let label = match spell.kind {
                SpellingKind::DidYouMean => "Did you mean:",
                SpellingKind::ShowingResultsFor => "Showing results for:",
            };
            let target_url = build_internal_search_href(
                doc.requested_provider,
                &spell.corrected_query,
                1,
            );
            html.push_str("<div class=\"spell-banner\">");
            html.push_str("<span class=\"spell-label\">");
            html.push_str(label);
            html.push_str("</span> <a class=\"spell-link\" href=\"");
            html.push_str(&escape_html_attr(&target_url));
            html.push_str("\">");
            html.push_str(&escape_html(&spell.corrected_query));
            html.push_str("</a></div>");
        }

        // Instant Answer
        if let Some(ref ia) = doc.instant_answer {
            self.push_instant_answer(&mut html, ia);
        }

        // Knowledge Panel
        if let Some(ref kp) = doc.knowledge_panel {
            self.push_knowledge_panel(&mut html, kp);
        }

        // Organic results
        if doc.results.is_empty() {
            html.push_str("<section class=\"empty-card\"><h2>No organic results found</h2><p>Try refining your keywords or switching search providers below.</p></section>");
        } else {
            html.push_str("<section class=\"results-list\" aria-label=\"Search results\">");
            let limit = if self.options.max_results == 0 {
                doc.results.len()
            } else {
                self.options.max_results
            };
            for item in doc.results.iter().take(limit) {
                self.push_result_card(&mut html, item);
            }
            html.push_str("</section>");
        }

        // News cards
        if !doc.news_results.is_empty() {
            html.push_str("<section class=\"news-section\"><h2>Top Stories</h2><div class=\"news-stack\">");
            for news in doc.news_results.iter().take(5) {
                html.push_str("<article class=\"news-card\">");
                html.push_str("<div class=\"news-meta\">");
                html.push_str(&escape_html(&news.source));
                if let Some(ref age) = news.age {
                    html.push_str(" · ");
                    html.push_str(&escape_html(age));
                }
                html.push_str("</div><a class=\"news-title\" href=\"");
                html.push_str(&escape_html_attr(&news.url));
                html.push_str("\">");
                html.push_str(&escape_html(&news.title));
                html.push_str("</a>");
                if !news.snippet.is_empty() {
                    html.push_str("<p class=\"news-snippet\">");
                    html.push_str(&escape_html(&news.snippet));
                    html.push_str("</p>");
                }
                html.push_str("</article>");
            }
            html.push_str("</div></section>");
        }

        // Related queries
        if !doc.related_queries.is_empty() {
            html.push_str("<section class=\"related-section\"><h2>Related Searches</h2><div class=\"related-list\">");
            for rq in doc.related_queries.iter().take(8) {
                let href = build_internal_search_href(doc.requested_provider, rq, 1);
                html.push_str("<a class=\"related-chip\" href=\"");
                html.push_str(&escape_html_attr(&href));
                html.push_str("\">");
                html.push_str(&escape_html(rq));
                html.push_str("</a>");
            }
            html.push_str("</div></section>");
        }

        // Pagination bar
        self.push_pagination(&mut html, doc.requested_provider, &doc.query);

        if self.options.show_switcher_on_success {
            self.push_engine_switcher(&mut html, doc.requested_provider, &doc.query);
        }

        html.push_str("</main>");

        if self.options.show_diagnostics_footer {
            html.push_str("<footer class=\"serp-footer\">");
            html.push_str("<span>");
            html.push_str(&escape_html(doc.attribution_provider.attribution_label()));
            html.push_str(" · ");
            html.push_str(&escape_html(&doc.diagnostics.parser_variant));
            html.push_str(" · ");
            html.push_str(&doc.results.len().to_string());
            html.push_str(" results</span></footer>");
        }

        html.push_str("</div></body></html>");
        html
    }

    /// Renders an honest, mobile-bounded error page when the user's selected
    /// search engine could not be reached across any of its own resolution steps,
    /// offering an explicit user-initiated engine switcher bar.
    pub fn render_unreachable_page(
        &self,
        query: &SearchQuery,
        attempts: &[StepAttemptLog],
        error: &SearchError,
    ) -> String {
        let mut html = String::with_capacity(8 * 1024);
        let title = format!("{} Unavailable - {}", query.provider.display_name(), query.raw_query);
        self.push_document_head(&mut html, &title, query.provider.accent_color());
        html.push_str("<body><div class=\"serp-shell\">");

        self.push_header(
            &mut html,
            &query.effective_query(),
            query.provider,
            query.provider,
            None,
            None,
        );

        html.push_str("<main class=\"serp-main\">");
        html.push_str("<section class=\"error-card\" data-nirvana-unavailable=\"1\" role=\"alert\">");
        html.push_str("<h1>");
        html.push_str(&escape_html(query.provider.display_name()));
        html.push_str(" could not complete this search</h1>");
        html.push_str("<p class=\"error-reason\">");
        html.push_str(&escape_html(&error.to_string()));
        html.push_str("</p>");
        html.push_str("<p class=\"error-guarantee\">Nirvana never silently swaps your chosen search engine behind your back. Open live interactive view to complete any site check directly, or choose another engine below:</p>");
        let live_href = build_internal_live_href(query.provider, &query.effective_query());
        html.push_str("<div class=\"engine-switcher\" role=\"navigation\" aria-label=\"Live fallback\"><a class=\"switcher-btn\" href=\"");
        html.push_str(&escape_html_attr(&live_href));
        html.push_str("\">Open ");
        html.push_str(&escape_html(query.provider.display_name()));
        html.push_str(" Live View</a></div>");

        self.push_engine_switcher(&mut html, query.provider, &query.effective_query());

        if !attempts.is_empty() {
            html.push_str("<details class=\"attempts-details\"><summary>Resolution attempts (");
            html.push_str(&attempts.len().to_string());
            html.push_str(")</summary><ul class=\"attempts-list\">");
            for att in attempts {
                html.push_str("<li><strong>");
                html.push_str(&escape_html(att.step.label()));
                html.push_str("</strong>: ");
                html.push_str(&escape_html(&att.detail));
                html.push_str("</li>");
            }
            html.push_str("</ul></details>");
        }

        html.push_str("</section></main></div></body></html>");
        html
    }

    fn push_document_head(&self, html: &mut String, title: &str, accent: &str) {
        html.push_str("<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">");
        html.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0, maximum-scale=5.0\">");
        html.push_str("<title>");
        html.push_str(&escape_html(title));
        html.push_str("</title><style>");
        html.push_str(&build_mobile_bounded_css(self.options.theme, accent));
        html.push_str("</style></head>");
    }

    fn push_header(
        &self,
        html: &mut String,
        query: &str,
        requested: SearchProvider,
        attribution: SearchProvider,
        step: Option<SearchResolutionStep>,
        stats_hint: Option<&str>,
    ) {
        html.push_str("<header class=\"serp-header\">");
        html.push_str("<div class=\"brand-row\">");
        html.push_str("<span class=\"engine-badge\">");
        html.push_str(attribution.badge_text());
        html.push_str("</span>");
        html.push_str("<span class=\"attribution-label\">");
        html.push_str(&escape_html(attribution.attribution_label()));
        html.push_str("</span>");
        if let Some(st) = step {
            html.push_str("<span class=\"step-pill\">");
            html.push_str(&escape_html(st.label()));
            html.push_str("</span>");
        }
        html.push_str("</div>");

        html.push_str("<form class=\"search-form\" action=\"");
        html.push_str(requested.primary_origin());
        html.push_str("/search\" method=\"get\">");
        html.push_str("<input class=\"search-input\" type=\"search\" name=\"q\" value=\"");
        html.push_str(&escape_html_attr(query));
        html.push_str("\" aria-label=\"Search query\">");
        html.push_str("<button class=\"search-btn\" type=\"submit\">Search</button>");
        html.push_str("</form>");

        if let Some(stats) = stats_hint {
            html.push_str("<div class=\"stats-row\">");
            html.push_str(&escape_html(stats));
            html.push_str("</div>");
        }

        html.push_str("</header>");
    }

    fn push_instant_answer(&self, html: &mut String, ia: &InstantAnswer) {
        html.push_str("<section class=\"ia-card\" aria-label=\"Instant Answer\">");
        html.push_str("<div class=\"ia-badge\">");
        html.push_str(ia.kind.badge());
        html.push_str("</div>");
        html.push_str("<h2 class=\"ia-title\">");
        html.push_str(&escape_html(&ia.title));
        html.push_str("</h2><div class=\"ia-value\">");
        html.push_str(&escape_html(&ia.value));
        html.push_str("</div>");
        if !ia.detail.is_empty() {
            html.push_str("<p class=\"ia-detail\">");
            html.push_str(&escape_html(&ia.detail));
            html.push_str("</p>");
        }
        if let Some(ref url) = ia.source_url {
            html.push_str("<a class=\"ia-source\" href=\"");
            html.push_str(&escape_html_attr(url));
            html.push_str("\">");
            html.push_str(&escape_html(ia.source_name.as_deref().unwrap_or(url)));
            html.push_str("</a>");
        }
        html.push_str("</section>");
    }

    fn push_knowledge_panel(&self, html: &mut String, kp: &KnowledgePanel) {
        html.push_str("<aside class=\"kp-card\" aria-label=\"Knowledge Panel\">");
        html.push_str("<h2 class=\"kp-title\">");
        html.push_str(&escape_html(&kp.title));
        html.push_str("</h2>");
        if let Some(ref sub) = kp.subtitle {
            html.push_str("<div class=\"kp-subtitle\">");
            html.push_str(&escape_html(sub));
            html.push_str("</div>");
        }
        if !kp.description.is_empty() {
            html.push_str("<p class=\"kp-desc\">");
            html.push_str(&escape_html(&kp.description));
            html.push_str("</p>");
        }
        if !kp.facts.is_empty() {
            html.push_str("<dl class=\"kp-facts\">");
            for (k, v) in kp.facts.iter().take(10) {
                html.push_str("<div class=\"kp-fact-row\"><dt>");
                html.push_str(&escape_html(k));
                html.push_str("</dt><dd>");
                html.push_str(&escape_html(v));
                html.push_str("</dd></div>");
            }
            html.push_str("</dl>");
        }
        if let Some(ref url) = kp.source_url {
            html.push_str("<a class=\"kp-source\" href=\"");
            html.push_str(&escape_html_attr(url));
            html.push_str("\">");
            html.push_str(&escape_html(kp.source_name.as_deref().unwrap_or("Source")));
            html.push_str("</a>");
        }
        html.push_str("</aside>");
    }

    fn push_result_card(&self, html: &mut String, item: &SerpResultItem) {
        html.push_str("<article class=\"result-card\">");
        html.push_str("<div class=\"result-site-row\">");
        if !item.favicon_host.is_empty() {
            html.push_str("<span class=\"site-dot\">");
            let initial = item
                .favicon_host
                .chars()
                .next()
                .map_or('W', |c| c.to_ascii_uppercase());
            html.push(initial);
            html.push_str("</span>");
        }
        html.push_str("<span class=\"result-breadcrumb\">");
        html.push_str(&escape_html(&item.display_url));
        html.push_str("</span>");
        if item.is_amp {
            html.push_str("<span class=\"amp-pill\">AMP</span>");
        }
        html.push_str("</div>");

        html.push_str("<h3 class=\"result-title\"><a href=\"");
        html.push_str(&escape_html_attr(&item.url));
        html.push_str("\">");
        html.push_str(&escape_html(&item.title));
        html.push_str("</a></h3>");

        if !item.snippet.is_empty() || item.published_date.is_some() {
            html.push_str("<p class=\"result-snippet\">");
            if let Some(ref dt) = item.published_date {
                html.push_str("<span class=\"result-date\">");
                html.push_str(&escape_html(dt));
                html.push_str(" — </span>");
            }
            html.push_str(&escape_html(&item.snippet));
            html.push_str("</p>");
        }

        if !item.sitelinks.is_empty() {
            html.push_str("<div class=\"sitelinks-grid\">");
            for sl in &item.sitelinks {
                html.push_str("<a class=\"sitelink-item\" href=\"");
                html.push_str(&escape_html_attr(&sl.url));
                html.push_str("\"><span class=\"sitelink-title\">");
                html.push_str(&escape_html(&sl.title));
                html.push_str("</span>");
                if !sl.snippet.is_empty() {
                    html.push_str("<span class=\"sitelink-snippet\">");
                    html.push_str(&escape_html(&truncate_with_ellipsis(&sl.snippet, 80)));
                    html.push_str("</span>");
                }
                html.push_str("</a>");
            }
            html.push_str("</div>");
        }
        html.push_str("</article>");
    }

    fn push_pagination(&self, html: &mut String, provider: SearchProvider, query: &str) {
        let cur = self.options.current_page.max(1);
        html.push_str("<nav class=\"pagination-bar\" aria-label=\"Pages\">");
        if cur > 1 {
            let prev = build_internal_search_href(provider, query, cur - 1);
            html.push_str("<a class=\"page-btn\" href=\"");
            html.push_str(&escape_html_attr(&prev));
            html.push_str("\">Previous</a>");
        }
        html.push_str("<span class=\"page-indicator\">Page ");
        html.push_str(&cur.to_string());
        html.push_str("</span>");
        let next = build_internal_search_href(provider, query, cur + 1);
        html.push_str("<a class=\"page-btn\" href=\"");
        html.push_str(&escape_html_attr(&next));
        html.push_str("\">Next</a></nav>");
    }

    fn push_engine_switcher(&self, html: &mut String, current: SearchProvider, query: &str) {
        html.push_str("<div class=\"engine-switcher\" role=\"navigation\" aria-label=\"Switch search engine\">");
        for &provider in SearchProvider::all() {
            if provider == current {
                continue;
            }
            let url = build_internal_search_href(provider, query, 1);
            html.push_str("<a class=\"switcher-btn\" href=\"");
            html.push_str(&escape_html_attr(&url));
            html.push_str("\">Try ");
            html.push_str(&escape_html(provider.display_name()));
            html.push_str("</a>");
        }
        html.push_str("</div>");
    }
}

fn build_internal_search_href(provider: SearchProvider, query: &str, page: u32) -> String {
    let sq = SearchQuery::new(provider, query).with_page(page);
    let builder = SearchRequestBuilder::default();
    if let Ok(req) = builder.build_primary(&sq) {
        req.url
    } else {
        format!("{}/search?q={}", provider.primary_origin(), url_encode_plus(query))
    }
}

/// Generates the strict `100vw` mobile-bounded stylesheet used by [`SerpHtmlRenderer`].
fn build_mobile_bounded_css(theme: SerpRenderTheme, accent: &str) -> String {
    let (bg, surface, text, muted, border, link, chip_bg) = match theme {
        SerpRenderTheme::Dark => (
            "#111318",
            "#1c1f26",
            "#e8eaed",
            "#9aa0a6",
            "#2d3139",
            "#8ab4f8",
            "#272b33",
        ),
        SerpRenderTheme::Light | SerpRenderTheme::System => (
            "#f4f6f8",
            "#ffffff",
            "#1f1f1f",
            "#5f6368",
            "#e0e3e7",
            "#1a0dab",
            "#eef2f7",
        ),
    };

    let mut css = format!(
        "*,*::before,*::after{{box-sizing:border-box;}}\
         html,body{{width:100%;max-width:100vw;margin:0;padding:0;overflow-x:hidden;background:{bg};color:{text};font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;font-size:15px;line-height:1.45;-webkit-text-size-adjust:100%;}}\
         .serp-shell,.serp-header,.serp-main,.serp-footer,.result-card,.kp-card,.ia-card,.error-card,.sitelinks-grid,.related-list,.news-stack{{width:100%;max-width:100%;overflow-x:hidden;overflow-wrap:anywhere;word-break:break-word;}}\
         .serp-header{{background:{surface};border-bottom:1px solid {border};padding:12px 12px 10px;}}\
         .brand-row{{display:flex;align-items:center;gap:8px;flex-wrap:wrap;margin-bottom:8px;}}\
         .engine-badge{{display:inline-flex;align-items:center;justify-content:center;width:24px;height:24px;border-radius:50%;background:{accent};color:#fff;font-weight:700;font-size:13px;flex-shrink:0;}}\
         .attribution-label{{font-weight:600;font-size:14px;color:{text};}}\
         .step-pill{{font-size:11px;color:{muted};background:{chip_bg};padding:2px 8px;border-radius:999px;max-width:100%;}}\
         .search-form{{display:flex;gap:8px;width:100%;max-width:100%;}}\
         .search-input{{flex:1 1 auto;min-width:0;width:100%;height:42px;padding:0 12px;border:1px solid {border};border-radius:21px;background:{bg};color:{text};font-size:15px;}}\
         .search-btn{{flex:0 0 auto;height:42px;padding:0 16px;border:none;border-radius:21px;background:{accent};color:#fff;font-weight:600;font-size:14px;}}\
         .stats-row{{margin-top:6px;font-size:12px;color:{muted};}}\
         .serp-main{{padding:10px 10px 20px;display:flex;flex-direction:column;gap:10px;max-width:740px;margin:0 auto;}}\
         .notice-banner,.spell-banner{{background:{surface};border:1px solid {border};border-left:4px solid {accent};border-radius:10px;padding:10px 12px;font-size:13px;}}\
         .spell-link{{color:{link};font-weight:600;text-decoration:none;}}\
         .ia-card,.kp-card,.result-card,.news-card,.empty-card,.error-card{{background:{surface};border:1px solid {border};border-radius:12px;padding:12px;}}\
         .ia-badge{{display:inline-block;font-size:11px;font-weight:700;text-transform:uppercase;color:{accent};margin-bottom:4px;}}\
         .ia-title,.kp-title{{margin:0 0 4px;font-size:17px;font-weight:700;}}\
         .ia-value{{font-size:20px;font-weight:600;margin:4px 0;}}\
         .ia-detail,.kp-desc,.result-snippet,.news-snippet,.error-reason,.error-guarantee{{margin:6px 0 0;font-size:14px;color:{text};}}\
         .kp-subtitle{{font-size:13px;color:{muted};margin-bottom:6px;}}\
         .kp-facts{{margin:8px 0 0;padding:0;display:flex;flex-direction:column;gap:4px;}}\
         .kp-fact-row{{display:flex;gap:6px;flex-wrap:wrap;font-size:13px;}}\
         .kp-fact-row dt{{font-weight:600;color:{muted};margin:0;}}\
         .kp-fact-row dd{{margin:0;color:{text};}}\
         .result-site-row{{display:flex;align-items:center;gap:6px;min-width:0;margin-bottom:4px;}}\
         .site-dot{{display:inline-flex;align-items:center;justify-content:center;width:18px;height:18px;border-radius:50%;background:{chip_bg};color:{text};font-size:11px;font-weight:700;flex-shrink:0;}}\
         .result-breadcrumb{{font-size:12px;color:{muted};min-width:0;overflow-wrap:anywhere;}}\
         .amp-pill{{font-size:10px;padding:1px 5px;border-radius:4px;background:{chip_bg};color:{muted};flex-shrink:0;}}\
         .result-title{{margin:0;font-size:17px;line-height:1.3;font-weight:600;}}\
         .result-title a,.news-title,.ia-source,.kp-source{{color:{link};text-decoration:none;overflow-wrap:anywhere;}}\
         .result-date{{color:{muted};font-size:13px;}}\
         .sitelinks-grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:8px;margin-top:8px;padding-top:8px;border-top:1px solid {border};}}\
         .sitelink-item{{display:flex;flex-direction:column;gap:2px;padding:6px 8px;border-radius:8px;background:{chip_bg};text-decoration:none;min-width:0;}}\
         .sitelink-title{{color:{link};font-size:13px;font-weight:600;}}\
         .sitelink-snippet{{color:{muted};font-size:12px;}}\
         .news-section h2,.related-section h2{{margin:4px 0 8px;font-size:15px;font-weight:700;}}\
         .news-stack{{display:flex;flex-direction:column;gap:8px;}}\
         .news-meta{{font-size:12px;color:{muted};margin-bottom:2px;}}\
         .related-list,.engine-switcher{{display:flex;flex-wrap:wrap;gap:8px;width:100%;max-width:100%;}}\
         .related-chip,.switcher-btn,.page-btn{{display:inline-flex;align-items:center;min-height:40px;padding:8px 12px;border-radius:20px;background:{surface};border:1px solid {border};color:{text};text-decoration:none;font-size:13px;font-weight:500;max-width:100%;}}\
         .pagination-bar{{display:flex;align-items:center;justify-content:space-between;gap:8px;padding-top:6px;}}\
         .page-indicator{{font-size:13px;color:{muted};}}\
         .serp-footer{{padding:12px;text-align:center;font-size:12px;color:{muted};}}\
         .attempts-details{{margin-top:12px;font-size:13px;color:{muted};}}\
         .attempts-list{{padding-left:18px;margin:6px 0 0;}}"
    );

    if theme == SerpRenderTheme::System {
        css.push_str(
            "@media (prefers-color-scheme: dark){\
             html,body{background:#111318;color:#e8eaed;}\
             .serp-header,.notice-banner,.spell-banner,.ia-card,.kp-card,.result-card,.news-card,.empty-card,.error-card,.related-chip,.switcher-btn,.page-btn{background:#1c1f26;border-color:#2d3139;color:#e8eaed;}\
             .search-input{background:#111318;border-color:#2d3139;color:#e8eaed;}\
             .result-title a,.spell-link,.news-title,.sitelink-title{color:#8ab4f8;}\
             .sitelink-item,.step-pill,.site-dot,.amp-pill{background:#272b33;}\
             }",
        );
    }

    css
}

// ============================================================================
// SECTION 12: LIVE QUERY DISPATCHER & SHARED HTTP CLIENT TRANSPORT
// ============================================================================

/// HTTP response returned by a [`SearchTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportResponse {
    /// HTTP status code (e.g. `200`, `429`).
    pub status: u16,
    /// Final URL after HTTP redirects.
    pub final_url: String,
    /// Decoded UTF-8 response body.
    pub body: String,
}

/// Transport abstraction allowing live execution via [`crate::client::shared`]
/// as well as deterministic offline integration tests.
pub trait SearchTransport {
    /// Executes an HTTP GET request with the provided Chrome headers and timeout.
    fn send_get(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<TransportResponse, String>;
}

/// Live production transport backed by [`nirvana_net::client::shared`], inheriting
/// ALPN HTTP/2, connection pooling, redirect handling, `zstd`/`br`/`gzip` decode,
/// and IPv4-first / dual-stack fallback.
#[derive(Debug, Clone, Default)]
pub struct HttpClientTransport {
    /// Maximum response body size accepted from a search engine (default 8 MiB).
    pub body_limit: Option<usize>,
}

impl HttpClientTransport {
    /// Creates a transport with a custom body size limit in bytes.
    pub fn with_body_limit(body_limit: usize) -> Self {
        Self {
            body_limit: Some(body_limit),
        }
    }
}

impl SearchTransport for HttpClientTransport {
    fn send_get(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<TransportResponse, String> {
        let parsed = Url::parse(url).map_err(|e| format!("bad search URL {url}: {e:?}"))?;
        let body_limit = self.body_limit.unwrap_or(8 * 1024 * 1024);
        let make_opts = |family: IpFamily| Options {
            family,
            resolve_timeout: timeout.min(Duration::from_secs(3)),
            connect_timeout: timeout.min(Duration::from_secs(4)),
            response_timeout: timeout,
            total_timeout: timeout + Duration::from_secs(2),
            body_limit,
            max_redirects: 8,
        };

        let shared_client = client::shared();
        let reply = match shared_client.send("GET", &parsed, headers, None, &make_opts(IpFamily::Ipv4Only)) {
            Ok(r) => r,
            Err(err)
                if err.is_connect_failure()
                    || matches!(err, ClientError::Tls(_) | ClientError::Timeout) =>
            {
                shared_client
                    .send("GET", &parsed, headers, None, &make_opts(IpFamily::Any))
                    .map_err(|e| e.to_string())?
            }
            Err(err) => return Err(err.to_string()),
        };

        let body = String::from_utf8_lossy(&reply.body).into_owned();
        Ok(TransportResponse {
            status: reply.status,
            final_url: reply.url,
            body,
        })
    }
}

/// Outcome of executing a search across a provider's strict resolution chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchAttemptOutcome {
    /// A step in the chosen engine's own resolution chain succeeded with usable results.
    Success {
        /// Parsed structured SERP document.
        document: Box<SerpDocument>,
        /// Rendered mobile-bounded (`100vw`) HTML5 document.
        rendered_html: String,
        /// Ordered log of resolution steps tried.
        attempts: Vec<StepAttemptLog>,
    },
    /// Every step in the chosen engine's resolution chain was blocked or unreachable.
    /// No silent cross-engine fallback (e.g. DuckDuckGo for Google) was performed.
    EngineUnavailable {
        /// Provider the user asked for.
        requested_provider: SearchProvider,
        /// Log of every failed attempt.
        attempts: Vec<StepAttemptLog>,
        /// Mobile-bounded error page with explicit user-clickable engine switcher.
        fallback_switcher_html: String,
        /// Aggregate error reason.
        reason: SearchError,
    },
}

impl SearchAttemptOutcome {
    /// Returns `true` if search resolution succeeded.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success { .. })
    }

    /// Returns the rendered HTML regardless of whether it is a SERP or error switcher page.
    pub fn html(&self) -> &str {
        match self {
            Self::Success { rendered_html, .. } => rendered_html,
            Self::EngineUnavailable {
                fallback_switcher_html,
                ..
            } => fallback_switcher_html,
        }
    }
}

/// Orchestrates multi-step per-engine search resolution, wall detection, SERP
/// parsing, and mobile-bounded HTML rendering.
#[derive(Debug, Clone)]
pub struct SearchDispatcher {
    /// Request and Chrome Mobile header builder.
    pub request_builder: SearchRequestBuilder,
    /// Mobile-bounded SERP HTML renderer.
    pub renderer: SerpHtmlRenderer,
    /// Per-step network request timeout.
    pub per_step_timeout: Duration,
}

impl Default for SearchDispatcher {
    fn default() -> Self {
        Self {
            request_builder: SearchRequestBuilder::default(),
            renderer: SerpHtmlRenderer::default(),
            per_step_timeout: Duration::from_secs(8),
        }
    }
}

impl SearchDispatcher {
    /// Creates a dispatcher with custom request builder, renderer, and timeout.
    pub fn new(
        request_builder: SearchRequestBuilder,
        renderer: SerpHtmlRenderer,
        per_step_timeout: Duration,
    ) -> Self {
        Self {
            request_builder,
            renderer,
            per_step_timeout,
        }
    }

    /// Executes a live search using [`crate::client::shared`] (`HttpClientTransport`).
    pub fn execute_search(&self, query: &SearchQuery) -> SearchAttemptOutcome {
        let transport = HttpClientTransport::default();
        self.execute_with_transport(query, &transport)
    }

    /// Executes a search using a caller-supplied [`SearchTransport`].
    ///
    /// Strictly enforces the provider isolation invariant:
    /// - Google tries `GoogleDirect` -> `GoogleMobileHtml` (`gbv=1`) -> `StartpageSyndicated`.
    /// - It NEVER silently invokes DuckDuckGo, Bing, Brave, or Ecosia when Google is chosen.
    pub fn execute_with_transport<T: SearchTransport>(
        &self,
        query: &SearchQuery,
        transport: &T,
    ) -> SearchAttemptOutcome {
        let requests = match self.request_builder.build_chain(query) {
            Ok(reqs) => reqs,
            Err(err) => {
                let err_html = self.renderer.render_unreachable_page(query, &[], &err);
                return SearchAttemptOutcome::EngineUnavailable {
                    requested_provider: query.provider,
                    attempts: Vec::new(),
                    fallback_switcher_html: err_html,
                    reason: err,
                };
            }
        };

        let mut attempts: Vec<StepAttemptLog> = Vec::with_capacity(requests.len());
        let mut failures: Vec<StepFailure> = Vec::with_capacity(requests.len());

        for req in requests {
            // Double-check strict attribution guard before sending over the wire
            if !query.provider.permits_attribution(req.serving_provider) {
                let msg = format!(
                    "blocked disallowed cross-engine fallback {} -> {}",
                    query.provider, req.serving_provider
                );
                attempts.push(StepAttemptLog {
                    step: req.step,
                    serving_provider: req.serving_provider,
                    url: req.url.clone(),
                    http_status: None,
                    succeeded: false,
                    detail: msg.clone(),
                });
                failures.push(StepFailure {
                    step: req.step,
                    url: req.url,
                    reason: msg,
                });
                continue;
            }

            let resp = match transport.send_get(&req.url, &req.headers, self.per_step_timeout) {
                Ok(r) => r,
                Err(net_err) => {
                    attempts.push(StepAttemptLog {
                        step: req.step,
                        serving_provider: req.serving_provider,
                        url: req.url.clone(),
                        http_status: None,
                        succeeded: false,
                        detail: net_err.clone(),
                    });
                    failures.push(StepFailure {
                        step: req.step,
                        url: req.url,
                        reason: net_err,
                    });
                    continue;
                }
            };

            let wall = SearchWallDetector::detect(
                req.serving_provider,
                resp.status,
                &resp.final_url,
                &resp.body,
            );
            if let WallDetectionResult::Blocked(reason) = wall {
                let detail = format!("blocked: {reason}");
                attempts.push(StepAttemptLog {
                    step: req.step,
                    serving_provider: req.serving_provider,
                    url: req.url.clone(),
                    http_status: Some(resp.status),
                    succeeded: false,
                    detail: detail.clone(),
                });
                failures.push(StepFailure {
                    step: req.step,
                    url: req.url,
                    reason: detail,
                });
                continue;
            }

            match SerpParser::parse_for_step(query, req.step, &resp.body) {
                Ok(doc) if doc.is_usable() => {
                    let mut opts = self.renderer.options.clone();
                    opts.current_page = query.page;
                    let page_renderer = SerpHtmlRenderer::new(opts);
                    let rendered_html = page_renderer.render_serp(&doc);
                    attempts.push(StepAttemptLog {
                        step: req.step,
                        serving_provider: req.serving_provider,
                        url: req.url,
                        http_status: Some(resp.status),
                        succeeded: true,
                        detail: format!("extracted {} organic results", doc.results.len()),
                    });
                    return SearchAttemptOutcome::Success {
                        document: Box::new(doc),
                        rendered_html,
                        attempts,
                    };
                }
                Ok(_) => {
                    let detail = "parsed zero organic results or instant answers".to_string();
                    attempts.push(StepAttemptLog {
                        step: req.step,
                        serving_provider: req.serving_provider,
                        url: req.url.clone(),
                        http_status: Some(resp.status),
                        succeeded: false,
                        detail: detail.clone(),
                    });
                    failures.push(StepFailure {
                        step: req.step,
                        url: req.url,
                        reason: detail,
                    });
                }
                Err(parse_err) => {
                    let detail = parse_err.to_string();
                    attempts.push(StepAttemptLog {
                        step: req.step,
                        serving_provider: req.serving_provider,
                        url: req.url.clone(),
                        http_status: Some(resp.status),
                        succeeded: false,
                        detail: detail.clone(),
                    });
                    failures.push(StepFailure {
                        step: req.step,
                        url: req.url,
                        reason: detail,
                    });
                }
            }
        }

        let agg_err = SearchError::AllStepsExhausted {
            provider: query.provider,
            attempts: failures,
        };
        let mut opts = self.renderer.options.clone();
        opts.current_page = query.page;
        let page_renderer = SerpHtmlRenderer::new(opts);
        let fallback_switcher_html =
            page_renderer.render_unreachable_page(query, &attempts, &agg_err);

        SearchAttemptOutcome::EngineUnavailable {
            requested_provider: query.provider,
            attempts,
            fallback_switcher_html,
            reason: agg_err,
        }
    }

    /// Executes an official Google Programmable Search JSON API request (`customsearch/v1`)
    /// using caller-supplied API Key and Search Engine ID (`cx`).
    pub fn execute_google_custom_search(
        &self,
        query: &SearchQuery,
        api_key: &str,
        cx: &str,
    ) -> SearchAttemptOutcome {
        let transport = HttpClientTransport::default();
        self.execute_google_custom_search_with_transport(query, api_key, cx, &transport)
    }

    /// Transport-injectable variant of [`Self::execute_google_custom_search`] for unit tests.
    pub fn execute_google_custom_search_with_transport<T: SearchTransport>(
        &self,
        query: &SearchQuery,
        api_key: &str,
        cx: &str,
        transport: &T,
    ) -> SearchAttemptOutcome {
        let effective = query.effective_query();
        let req_url = match build_google_custom_search_url(&effective, api_key, cx, query.page) {
            Ok(u) => u,
            Err(err) => {
                let html = self.renderer.render_unreachable_page(query, &[], &err);
                return SearchAttemptOutcome::EngineUnavailable {
                    requested_provider: SearchProvider::Google,
                    attempts: Vec::new(),
                    fallback_switcher_html: html,
                    reason: err,
                };
            }
        };
        let headers = vec![
            ("Accept".to_string(), "application/json".to_string()),
            ("Accept-Encoding".to_string(), "gzip, deflate, br".to_string()),
        ];
        let mut attempts = Vec::new();
        let resp = match transport.send_get(&req_url, &headers, self.per_step_timeout) {
            Ok(r) => r,
            Err(net_err) => {
                let err = SearchError::Network(net_err.clone());
                attempts.push(StepAttemptLog {
                    step: SearchResolutionStep::GoogleCustomSearchApi,
                    serving_provider: SearchProvider::Google,
                    url: "https://www.googleapis.com/customsearch/v1".to_string(),
                    http_status: None,
                    succeeded: false,
                    detail: net_err,
                });
                let html = self.renderer.render_unreachable_page(query, &attempts, &err);
                return SearchAttemptOutcome::EngineUnavailable {
                    requested_provider: SearchProvider::Google,
                    attempts,
                    fallback_switcher_html: html,
                    reason: err,
                };
            }
        };
        if !(200..300).contains(&resp.status) {
            let err = SearchError::HttpStatus {
                status: resp.status,
                provider: SearchProvider::Google,
                url: "https://www.googleapis.com/customsearch/v1".to_string(),
            };
            attempts.push(StepAttemptLog {
                step: SearchResolutionStep::GoogleCustomSearchApi,
                serving_provider: SearchProvider::Google,
                url: "https://www.googleapis.com/customsearch/v1".to_string(),
                http_status: Some(resp.status),
                succeeded: false,
                detail: err.to_string(),
            });
            let html = self.renderer.render_unreachable_page(query, &attempts, &err);
            return SearchAttemptOutcome::EngineUnavailable {
                requested_provider: SearchProvider::Google,
                attempts,
                fallback_switcher_html: html,
                reason: err,
            };
        }
        match parse_google_custom_search_json(&effective, &resp.body) {
            Ok(doc) if doc.is_usable() => {
                let mut opts = self.renderer.options.clone();
                opts.current_page = query.page;
                let page_renderer = SerpHtmlRenderer::new(opts);
                let rendered_html = page_renderer.render_serp(&doc);
                attempts.push(StepAttemptLog {
                    step: SearchResolutionStep::GoogleCustomSearchApi,
                    serving_provider: SearchProvider::Google,
                    url: "https://www.googleapis.com/customsearch/v1".to_string(),
                    http_status: Some(resp.status),
                    succeeded: true,
                    detail: format!("extracted {} official Google API results", doc.results.len()),
                });
                SearchAttemptOutcome::Success {
                    document: Box::new(doc),
                    rendered_html,
                    attempts,
                }
            }
            Ok(_) => {
                let err = SearchError::EmptySerp {
                    provider: SearchProvider::Google,
                    url: "https://www.googleapis.com/customsearch/v1".to_string(),
                };
                attempts.push(StepAttemptLog {
                    step: SearchResolutionStep::GoogleCustomSearchApi,
                    serving_provider: SearchProvider::Google,
                    url: "https://www.googleapis.com/customsearch/v1".to_string(),
                    http_status: Some(resp.status),
                    succeeded: false,
                    detail: "empty Google Custom Search response".to_string(),
                });
                let html = self.renderer.render_unreachable_page(query, &attempts, &err);
                SearchAttemptOutcome::EngineUnavailable {
                    requested_provider: SearchProvider::Google,
                    attempts,
                    fallback_switcher_html: html,
                    reason: err,
                }
            }
            Err(err) => {
                attempts.push(StepAttemptLog {
                    step: SearchResolutionStep::GoogleCustomSearchApi,
                    serving_provider: SearchProvider::Google,
                    url: "https://www.googleapis.com/customsearch/v1".to_string(),
                    http_status: Some(resp.status),
                    succeeded: false,
                    detail: err.to_string(),
                });
                let html = self.renderer.render_unreachable_page(query, &attempts, &err);
                SearchAttemptOutcome::EngineUnavailable {
                    requested_provider: SearchProvider::Google,
                    attempts,
                    fallback_switcher_html: html,
                    reason: err,
                }
            }
        }
    }
}

/// Builds the official Google Programmable Search JSON API v1 URL (`customsearch.googleapis.com` / `www.googleapis.com`).
pub fn build_google_custom_search_url(
    query: &str,
    api_key: &str,
    cx: &str,
    page: u32,
) -> Result<String, SearchError> {
    let q = query.trim();
    if q.is_empty() {
        return Err(SearchError::EmptyQuery);
    }
    let key_clean = api_key.trim();
    let cx_clean = cx.trim();
    if key_clean.is_empty() || cx_clean.is_empty() {
        return Err(SearchError::InvalidUrl(
            "Google Custom Search requires non-empty API key and Search Engine ID (cx)".to_string(),
        ));
    }
    let start = page.saturating_sub(1).saturating_mul(10).saturating_add(1).min(91);
    Ok(format!(
        "https://www.googleapis.com/customsearch/v1?key={}&cx={}&q={}&start={start}&num=10",
        url_encode(key_clean),
        url_encode(cx_clean),
        url_encode(q)
    ))
}

/// Parses an official Google Programmable Search JSON API (`customsearch#search`) response
/// into a canonical [`SerpDocument`] without external JSON dependencies.
pub fn parse_google_custom_search_json(
    query: &str,
    raw_json: &str,
) -> Result<SerpDocument, SearchError> {
    let root = parse_json(raw_json)?;
    if let Some(err_obj) = root.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("Google Custom Search API returned an error");
        return Err(SearchError::ParseError(msg.to_string()));
    }
    let mut serp = new_empty_serp(
        SearchProvider::Google,
        query,
        SearchResolutionStep::GoogleCustomSearchApi,
        raw_json.len(),
        "google-custom-search-json",
    );
    if let Some(total) = root
        .get("searchInformation")
        .and_then(|s| s.get("formattedTotalResults"))
        .and_then(|v| v.as_str())
    {
        serp.total_results_hint = Some(format!("About {total} results (Official Google API)"));
    }
    if let Some(corrected) = root
        .get("spelling")
        .and_then(|s| s.get("correctedQuery"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(query.trim()))
    {
        serp.spelling_correction = Some(SpellingCorrection {
            original_query: query.to_string(),
            corrected_query: corrected.to_string(),
            kind: SpellingKind::DidYouMean,
        });
    }
    if let Some(JsonValue::Array(items)) = root.get("items") {
        for item in items {
            let link = item.get("link").and_then(|v| v.as_str()).unwrap_or("").trim();
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .map(strip_html_tags)
                .unwrap_or_default();
            if link.is_empty() || title.is_empty() || !is_safe_http_url(link) {
                serp.diagnostics.rejected_invalid_urls += 1;
                continue;
            }
            let snippet = item
                .get("snippet")
                .and_then(|v| v.as_str())
                .map(strip_html_tags)
                .unwrap_or_default();
            let display_url = item
                .get("displayLink")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format_display_breadcrumb(link));
            let favicon_host = extract_favicon_host(link);
            serp.results.push(SerpResultItem {
                rank: 0,
                title,
                url: link.to_string(),
                display_url,
                snippet,
                published_date: None,
                sitelinks: Vec::new(),
                favicon_host,
                is_amp: false,
            });
        }
    }
    finalize_serp_document(&mut serp);
    Ok(serp)
}

fn build_internal_live_href(provider: SearchProvider, query: &str) -> String {
    format!(
        "nirvana-live://search?engine={}&q={}",
        provider.id(),
        url_encode(query)
    )
}

// ============================================================================
// SECTION 13: QUERY OPERATOR PARSER, INSTANT MATH/UNITS, AND SERP CACHE
// ============================================================================

/// Structured breakdown of search operators parsed from a user's query string.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedQueryOperators {
    /// Positive search keywords (outside quoted phrases and operators).
    pub terms: Vec<String>,
    /// Quoted exact phrases (`"rust async"`).
    pub exact_phrases: Vec<String>,
    /// Excluded terms (`-spam`).
    pub excluded_terms: Vec<String>,
    /// `site:` domain filters.
    pub sites: Vec<String>,
    /// `filetype:` / `ext:` filters.
    pub filetypes: Vec<String>,
    /// `intitle:` constraints.
    pub intitle_terms: Vec<String>,
    /// `inurl:` constraints.
    pub inurl_terms: Vec<String>,
    /// Optional `define:` word lookup.
    pub define_term: Option<String>,
}

impl ParsedQueryOperators {
    /// Parses standard search operators (`site:`, `filetype:`, `ext:`, `intitle:`,
    /// `inurl:`, `define:`, `-exclude`, and `"exact phrase"`) cleanly without panicking.
    pub fn parse(raw: &str) -> Self {
        let mut parsed = Self::default();
        let tokens = tokenize_search_query(raw);

        for token in tokens {
            if token.starts_with('"') && token.ends_with('"') && token.len() >= 2 {
                let inner = token[1..token.len() - 1].trim();
                if !inner.is_empty() {
                    parsed.exact_phrases.push(inner.to_string());
                }
                continue;
            }
            if let Some(neg) = token.strip_prefix('-')
                && !neg.is_empty()
            {
                parsed.excluded_terms.push(neg.to_string());
                continue;
            }
            if let Some((key, val)) = token.split_once(':') {
                let clean_val = val.trim_matches('"').trim();
                if !clean_val.is_empty() {
                    match key.to_ascii_lowercase().as_str() {
                        "site" => {
                            parsed.sites.push(clean_val.to_string());
                            continue;
                        }
                        "filetype" | "ext" => {
                            parsed
                                .filetypes
                                .push(clean_val.trim_start_matches('.').to_string());
                            continue;
                        }
                        "intitle" => {
                            parsed.intitle_terms.push(clean_val.to_string());
                            continue;
                        }
                        "inurl" => {
                            parsed.inurl_terms.push(clean_val.to_string());
                            continue;
                        }
                        "define" => {
                            parsed.define_term = Some(clean_val.to_string());
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            parsed.terms.push(token);
        }

        parsed
    }

    /// Reconstructs a canonical query string normalized across operators.
    pub fn to_normalized_string(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for t in &self.terms {
            parts.push(t.clone());
        }
        for p in &self.exact_phrases {
            parts.push(format!("\"{p}\""));
        }
        for s in &self.sites {
            parts.push(format!("site:{s}"));
        }
        for f in &self.filetypes {
            parts.push(format!("filetype:{f}"));
        }
        for it in &self.intitle_terms {
            parts.push(format!("intitle:{it}"));
        }
        for iu in &self.inurl_terms {
            parts.push(format!("inurl:{iu}"));
        }
        if let Some(ref d) = self.define_term {
            parts.push(format!("define:{d}"));
        }
        for ex in &self.excluded_terms {
            parts.push(format!("-{ex}"));
        }
        parts.join(" ")
    }

    /// Returns `true` if the query is purely a single-line arithmetic or unit-conversion
    /// expression suitable for an instant local card alongside SERP results.
    pub fn try_local_instant_answer(&self, raw: &str) -> Option<InstantAnswer> {
        if let Some(val) = evaluate_instant_math(raw) {
            return Some(InstantAnswer {
                kind: InstantAnswerKind::Calculator,
                title: raw.trim().to_string(),
                value: format_clean_float(val),
                detail: "Computed locally".to_string(),
                source_name: Some("Nirvana Calculator".to_string()),
                source_url: None,
            });
        }
        if let Some((expr, converted, unit_label)) = evaluate_unit_conversion(raw) {
            return Some(InstantAnswer {
                kind: InstantAnswerKind::Conversion,
                title: expr,
                value: format!("{} {unit_label}", format_clean_float(converted)),
                detail: "Unit conversion".to_string(),
                source_name: Some("Nirvana Converter".to_string()),
                source_url: None,
            });
        }
        None
    }
}

fn tokenize_search_query(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in raw.trim().chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            current.push(ch);
            if !in_quotes {
                tokens.push(std::mem::take(&mut current));
            }
        } else if ch.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Evaluates basic arithmetic expressions (`+`, `-`, `*`, `/`, `%`, `^`, parentheses)
/// safely using a recursive-descent parser with depth guard.
pub fn evaluate_instant_math(expr: &str) -> Option<f64> {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    // Must contain at least one arithmetic operator so plain numbers ("2025") don't trigger calculator
    if !trimmed.contains(['+', '-', '*', '/', '^', '%']) {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut pos = 0usize;
    let val = parse_math_add_sub(bytes, &mut pos, 0)?;
    skip_math_ws(bytes, &mut pos);
    if pos != bytes.len() || !val.is_finite() {
        return None;
    }
    Some(val)
}

fn skip_math_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
}

fn parse_math_add_sub(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    if depth > 32 {
        return None;
    }
    let mut left = parse_math_mul_div(bytes, pos, depth + 1)?;
    loop {
        skip_math_ws(bytes, pos);
        let Some(&op) = bytes.get(*pos) else {
            break;
        };
        if op != b'+' && op != b'-' {
            break;
        }
        *pos += 1;
        let right = parse_math_mul_div(bytes, pos, depth + 1)?;
        left = if op == b'+' { left + right } else { left - right };
    }
    Some(left)
}

fn parse_math_mul_div(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    let mut left = parse_math_power(bytes, pos, depth + 1)?;
    loop {
        skip_math_ws(bytes, pos);
        let Some(&op) = bytes.get(*pos) else {
            break;
        };
        if !matches!(op, b'*' | b'/' | b'%') {
            break;
        }
        *pos += 1;
        let right = parse_math_power(bytes, pos, depth + 1)?;
        left = match op {
            b'*' => left * right,
            b'/' => {
                if right == 0.0 {
                    return None;
                }
                left / right
            }
            b'%' => {
                if right == 0.0 {
                    return None;
                }
                left % right
            }
            _ => unreachable!(),
        };
    }
    Some(left)
}

fn parse_math_power(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    let base = parse_math_unary(bytes, pos, depth + 1)?;
    skip_math_ws(bytes, pos);
    if bytes.get(*pos) == Some(&b'^') {
        *pos += 1;
        let exp = parse_math_power(bytes, pos, depth + 1)?;
        let res = base.powf(exp);
        if res.is_finite() { Some(res) } else { None }
    } else {
        Some(base)
    }
}

fn parse_math_unary(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    if depth > 32 {
        return None;
    }
    skip_math_ws(bytes, pos);
    if bytes.get(*pos) == Some(&b'-') {
        *pos += 1;
        return parse_math_unary(bytes, pos, depth + 1).map(|v| -v);
    }
    if bytes.get(*pos) == Some(&b'+') {
        *pos += 1;
        return parse_math_unary(bytes, pos, depth + 1);
    }
    parse_math_primary(bytes, pos, depth + 1)
}

fn parse_math_primary(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<f64> {
    skip_math_ws(bytes, pos);
    if bytes.get(*pos) == Some(&b'(') {
        *pos += 1;
        let v = parse_math_add_sub(bytes, pos, depth + 1)?;
        skip_math_ws(bytes, pos);
        if bytes.get(*pos) != Some(&b')') {
            return None;
        }
        *pos += 1;
        return Some(v);
    }
    let start = *pos;
    let mut seen_digit = false;
    let mut seen_dot = false;
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b.is_ascii_digit() {
            seen_digit = true;
            *pos += 1;
        } else if b == b'.' && !seen_dot {
            seen_dot = true;
            *pos += 1;
        } else {
            break;
        }
    }
    if !seen_digit {
        return None;
    }
    let slice = std::str::from_utf8(&bytes[start..*pos]).ok()?;
    slice.parse::<f64>().ok()
}

fn format_clean_float(val: f64) -> String {
    if (val.fract()).abs() < 1e-10 && val.abs() < 1e15 {
        format!("{}", val.round() as i64)
    } else {
        let s = format!("{val:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Evaluates common unit conversion queries (`"10 km to miles"`, `"100 c to f"`, `"5 kg in lb"`).
pub fn evaluate_unit_conversion(query: &str) -> Option<(String, f64, &'static str)> {
    let lower = normalize_whitespace(query).to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_ascii_whitespace().collect();
    if tokens.len() != 4 || !matches!(tokens[2], "to" | "in" | "into") {
        return None;
    }
    let amount = tokens[0].parse::<f64>().ok()?;
    if !amount.is_finite() {
        return None;
    }
    let from = normalize_unit_name(tokens[1])?;
    let to = normalize_unit_name(tokens[3])?;
    let (converted, label) = convert_unit_pair(amount, from, to)?;
    Some((
        format!("{} {from} to {label}", format_clean_float(amount)),
        converted,
        label,
    ))
}

fn normalize_unit_name(raw: &str) -> Option<&'static str> {
    match raw {
        "m" | "meter" | "meters" | "metre" | "metres" => Some("meters"),
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => Some("km"),
        "mi" | "mile" | "miles" => Some("miles"),
        "ft" | "foot" | "feet" => Some("feet"),
        "cm" | "centimeter" | "centimeters" => Some("cm"),
        "in" | "inch" | "inches" => Some("inches"),
        "kg" | "kilogram" | "kilograms" => Some("kg"),
        "g" | "gram" | "grams" => Some("grams"),
        "lb" | "lbs" | "pound" | "pounds" => Some("lbs"),
        "oz" | "ounce" | "ounces" => Some("oz"),
        "c" | "celsius" => Some("°C"),
        "f" | "fahrenheit" => Some("°F"),
        "k" | "kelvin" => Some("K"),
        _ => None,
    }
}

fn convert_unit_pair(val: f64, from: &str, to: &str) -> Option<(f64, &'static str)> {
    if from == to {
        return Some((val, canonical_unit_label(to)));
    }
    // Length -> meters
    let len_to_m = |u: &str| -> Option<f64> {
        match u {
            "meters" => Some(1.0),
            "km" => Some(1000.0),
            "cm" => Some(0.01),
            "miles" => Some(1609.344),
            "feet" => Some(0.3048),
            "inches" => Some(0.0254),
            _ => None,
        }
    };
    if let (Some(f_m), Some(t_m)) = (len_to_m(from), len_to_m(to)) {
        return Some(((val * f_m) / t_m, canonical_unit_label(to)));
    }

    // Mass -> grams
    let mass_to_g = |u: &str| -> Option<f64> {
        match u {
            "grams" => Some(1.0),
            "kg" => Some(1000.0),
            "lbs" => Some(453.59237),
            "oz" => Some(28.349523125),
            _ => None,
        }
    };
    if let (Some(f_g), Some(t_g)) = (mass_to_g(from), mass_to_g(to)) {
        return Some(((val * f_g) / t_g, canonical_unit_label(to)));
    }

    // Temperature
    let c = match from {
        "°C" => Some(val),
        "°F" => Some((val - 32.0) * 5.0 / 9.0),
        "K" => Some(val - 273.15),
        _ => None,
    }?;
    let out = match to {
        "°C" => c,
        "°F" => c * 9.0 / 5.0 + 32.0,
        "K" => c + 273.15,
        _ => return None,
    };
    Some((out, canonical_unit_label(to)))
}

fn canonical_unit_label(u: &str) -> &'static str {
    match u {
        "meters" => "meters",
        "km" => "km",
        "cm" => "cm",
        "miles" => "miles",
        "feet" => "feet",
        "inches" => "inches",
        "grams" => "grams",
        "kg" => "kg",
        "lbs" => "lbs",
        "oz" => "oz",
        "°C" => "°C",
        "°F" => "°F",
        "K" => "K",
        _ => "",
    }
}

/// Canonical cache key for a SERP response.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SerpCacheKey {
    /// Requested provider.
    pub provider: SearchProvider,
    /// Normalized lowercase effective query.
    pub normalized_query: String,
    /// 1-based page number.
    pub page: u32,
    /// Region code (empty for global).
    pub region_code: String,
    /// SafeSearch setting.
    pub safe_search: u8,
}

impl SerpCacheKey {
    /// Derives a normalized cache key from a [`SearchQuery`].
    pub fn from_query(query: &SearchQuery) -> Self {
        let safe_code = match query.safe_search {
            SafeSearchLevel::Off => 0,
            SafeSearchLevel::Moderate => 1,
            SafeSearchLevel::Strict => 2,
        };
        Self {
            provider: query.provider,
            normalized_query: normalize_whitespace(&query.effective_query()).to_ascii_lowercase(),
            page: query.page.max(1),
            region_code: query
                .region
                .country_code()
                .unwrap_or("")
                .to_ascii_uppercase(),
            safe_search: safe_code,
        }
    }
}

/// Statistics for [`SearchResultCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub insertions: u64,
    pub evictions: u64,
}

#[derive(Debug, Clone)]
struct CachedSerpEntry {
    document: SerpDocument,
    rendered_html: String,
    stored_at_ms: u64,
    last_used_seq: u64,
}

/// Deterministic in-memory TTL + LRU cache for parsed SERPs, enabling instant
/// back/forward navigation without re-triggering search engine bot walls.
#[derive(Debug, Clone)]
pub struct SearchResultCache {
    entries: BTreeMap<SerpCacheKey, CachedSerpEntry>,
    max_entries: usize,
    ttl_ms: u64,
    seq_counter: u64,
    stats: SearchCacheStats,
}

impl Default for SearchResultCache {
    fn default() -> Self {
        Self::new(64, 180_000)
    }
}

impl SearchResultCache {
    /// Creates a SERP cache with capacity `max_entries` and entry lifetime `ttl_ms`.
    pub fn new(max_entries: usize, ttl_ms: u64) -> Self {
        Self {
            entries: BTreeMap::new(),
            max_entries: max_entries.max(1),
            ttl_ms,
            seq_counter: 0,
            stats: SearchCacheStats::default(),
        }
    }

    /// Looks up a fresh cached SERP entry at `now_ms`.
    pub fn get(&mut self, query: &SearchQuery, now_ms: u64) -> Option<(SerpDocument, String)> {
        let key = SerpCacheKey::from_query(query);
        let expired = self
            .entries
            .get(&key)
            .is_some_and(|e| now_ms.saturating_sub(e.stored_at_ms) > self.ttl_ms);
        if expired {
            self.entries.remove(&key);
            self.stats.evictions += 1;
            self.stats.misses += 1;
            return None;
        }
        if let Some(entry) = self.entries.get_mut(&key) {
            self.seq_counter += 1;
            entry.last_used_seq = self.seq_counter;
            self.stats.hits += 1;
            Some((entry.document.clone(), entry.rendered_html.clone()))
        } else {
            self.stats.misses += 1;
            None
        }
    }

    /// Inserts or refreshes a SERP result in the cache at `now_ms`.
    pub fn put(
        &mut self,
        query: &SearchQuery,
        document: SerpDocument,
        rendered_html: String,
        now_ms: u64,
    ) {
        let key = SerpCacheKey::from_query(query);
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries
            && let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used_seq)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&lru_key);
            self.stats.evictions += 1;
        }
        self.seq_counter += 1;
        self.stats.insertions += 1;
        self.entries.insert(
            key,
            CachedSerpEntry {
                document,
                rendered_html,
                stored_at_ms: now_ms,
                last_used_seq: self.seq_counter,
            },
        );
    }

    /// Returns cache telemetry counters.
    pub fn stats(&self) -> SearchCacheStats {
        self.stats
    }

    /// Number of currently stored entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache holds zero entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Clears all cached SERP entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

impl SearchDispatcher {
    /// Executes a search using `cache` (at timestamp `now_ms`), serving fresh hits
    /// immediately and storing successful live/transport results for future lookups.
    pub fn execute_cached<T: SearchTransport>(
        &self,
        query: &SearchQuery,
        transport: &T,
        cache: &mut SearchResultCache,
        now_ms: u64,
    ) -> SearchAttemptOutcome {
        if let Some((document, rendered_html)) = cache.get(query, now_ms) {
            return SearchAttemptOutcome::Success {
                attempts: vec![StepAttemptLog {
                    step: document.resolved_via,
                    serving_provider: document.attribution_provider,
                    url: String::new(),
                    http_status: Some(200),
                    succeeded: true,
                    detail: "served from SERP session cache".to_string(),
                }],
                document: Box::new(document),
                rendered_html,
            };
        }

        let outcome = self.execute_with_transport(query, transport);
        if let SearchAttemptOutcome::Success {
            ref document,
            ref rendered_html,
            ..
        } = outcome
        {
            cache.put(query, (**document).clone(), rendered_html.clone(), now_ms);
        }
        outcome
    }
}

// ============================================================================
// SECTION 14: JSON-LD / PEOPLE-ALSO-ASK STRUCTURED METADATA ENRICHER
// ============================================================================

/// A People-Also-Ask / FAQ question-and-answer pair extracted from JSON-LD or HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaqItem {
    /// Question text.
    pub question: String,
    /// Clean decoded answer excerpt.
    pub answer: String,
    /// Optional source URL.
    pub url: Option<String>,
}

/// Structured metadata extracted from `<script type="application/ld+json">` blocks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SerpJsonLdSummary {
    /// Extracted FAQ / People-Also-Ask entries.
    pub faq_items: Vec<FaqItem>,
    /// Related item list links extracted from `ItemList` / `SearchResultsPage`.
    pub item_list_links: Vec<(String, String)>,
}

/// Extracts `FAQPage` and `ItemList` structured entries from `application/ld+json`
/// blocks embedded in an HTML SERP document.
pub fn extract_json_ld_from_html(html: &HtmlDocument) -> SerpJsonLdSummary {
    let mut summary = SerpJsonLdSummary::default();
    for sid in html.select("script[type='application/ld+json']") {
        let raw = html.raw_text(sid);
        let Ok(val) = parse_json(raw.trim()) else {
            continue;
        };
        collect_json_ld_value(&val, &mut summary);
    }
    summary
}

fn collect_json_ld_value(val: &JsonValue, summary: &mut SerpJsonLdSummary) {
    match val {
        JsonValue::Array(items) => {
            for item in items {
                collect_json_ld_value(item, summary);
            }
        }
        JsonValue::Object(entries) => {
            let type_str = entries
                .iter()
                .find(|(k, _)| k == "@type")
                .and_then(|(_, v)| v.as_str())
                .unwrap_or("");
            if type_str.eq_ignore_ascii_case("Question") {
                let q = entries
                    .iter()
                    .find(|(k, _)| k == "name")
                    .and_then(|(_, v)| v.as_str())
                    .map(strip_html_tags)
                    .unwrap_or_default();
                let accepted = entries
                    .iter()
                    .find(|(k, _)| k == "acceptedAnswer")
                    .map(|(_, v)| v);
                if let Some(ans_obj) = accepted {
                    let ans_text = ans_obj
                        .get("text")
                        .and_then(|v| v.as_str())
                        .map(strip_html_tags)
                        .unwrap_or_default();
                    let ans_url = ans_obj
                        .get("url")
                        .and_then(|v| v.as_str())
                        .filter(|u| is_safe_http_url(u))
                        .map(str::to_string);
                    if !q.is_empty() && !ans_text.is_empty() {
                        summary.faq_items.push(FaqItem {
                            question: q,
                            answer: ans_text,
                            url: ans_url,
                        });
                    }
                }
            } else if type_str.eq_ignore_ascii_case("ListItem")
                && let (Some(name), Some(url)) = (
                    entries
                        .iter()
                        .find(|(k, _)| k == "name")
                        .and_then(|(_, v)| v.as_str()),
                    entries
                        .iter()
                        .find(|(k, _)| k == "url")
                        .and_then(|(_, v)| v.as_str()),
                )
                && is_safe_http_url(url)
            {
                let clean_name = strip_html_tags(name);
                if !clean_name.is_empty() {
                    summary.item_list_links.push((clean_name, url.to_string()));
                }
            }
            for (_, child) in entries {
                if matches!(child, JsonValue::Array(_) | JsonValue::Object(_)) {
                    collect_json_ld_value(child, summary);
                }
            }
        }
        _ => {}
    }
}
