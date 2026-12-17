export type ProviderStatus = "ok" | "warning" | "error" | "stale" | "unknown";
export type ConfidenceLevel = "exact" | "estimated" | "unknown";
export type ProviderSource = "mock" | "native" | "remote";
export type AppLanguage = "system" | "en" | "zh-CN";
export type AppTheme = "system" | "light" | "dark";

export type QuotaWindow = {
  id: string;
  label: string;
  remaining?: number | null;
  used: number | null;
  limit: number | null;
  unit?: string | null;
  usedPercent: number | null;
  remainingPercent: number | null;
  warningRemaining?: number | null;
  resetAt: string | null;
  resetText?: string | null;
  confidence: ConfidenceLevel;
};

export type ProviderDiagnostics = {
  checkedAt: string;
  messages: string[];
  commandPath?: string | null;
  exitCode?: number | null;
  durationMs?: number | null;
  timedOut?: boolean | null;
  stderr?: string | null;
};

export type ProviderSnapshot = {
  id: string;
  name: string;
  status: ProviderStatus;
  source: ProviderSource;
  updatedAt: string | null;
  windows: QuotaWindow[];
  error?: string | null;
  diagnostics?: ProviderDiagnostics | null;
  metadata?: Record<string, unknown> | null;
};

export type AppSnapshot = {
  schemaVersion: 1;
  providers: ProviderSnapshot[];
  refreshedAt: string;
};

export type RefreshInstancePhase = "idle" | "queued" | "running";

export type RefreshOutcome =
  | "accepted"
  | "failed"
  | "superseded"
  | "disabled"
  | "canceled"
  | "internal-error";

export type RefreshScope = "all" | "provider";

/** Progress state of one provider instance (account/credential boundary). */
export type RefreshInstance = {
  instanceId: string;
  generation: number;
  phase: RefreshInstancePhase;
  flightId?: number;
  lastAttemptAt?: string;
  lastSuccessAt?: string;
  outcome?: RefreshOutcome;
  stale: boolean;
  rowIds: string[];
  /** Redacted reason of a failed attempt that produced no row (runner crash). */
  lastError?: string;
};

export type RefreshRound = {
  refreshId: number;
  scope: RefreshScope;
  targetId?: string;
  total: number;
  terminal: number;
  accepted: number;
  failed: number;
  superseded: number;
  canceled: number;
  startedAt: string;
  finishedAt?: string;
};

/**
 * RefreshViewV1 envelope: the authoritative view delivered by
 * `refresh-view-updated`, `get_refresh_view` and `request_refresh`.
 * Optional fields are omitted (never null) when absent.
 */
export type RefreshView = {
  schemaVersion: 1;
  sessionId: string;
  contextId: string;
  revision: number;
  snapshot: AppSnapshot | null;
  instances: RefreshInstance[];
  rounds: RefreshRound[];
  configPresentationRevision: number;
};

export type RefreshRequestScope =
  | { scope: "all" }
  | { scope: "provider"; providerId: string };

export type AppConfig = {
  schemaVersion: number;
  refreshIntervalSeconds: number;
  displayMode: "remaining" | "used";
  lowQuotaWarningThreshold: number;
  launchAtStartup?: boolean;
  logLevel?: "debug" | "info" | "warn" | "error" | string;
  logMaxBytes?: number;
  logQuotaData?: boolean;
  language: AppLanguage;
  theme?: AppTheme;
  networkProxy?: ProxyConfig | null;
  trayPopupPosition?: TrayPopupPosition | null;
  trayPopupSize?: TrayPopupSize | null;
  appUpdate?: AppUpdateSettings;
  localApi?: LocalApiSettings;
  notifications?: NotificationSettings;
  secretsStorage?: SecretStorageMode;
  secretsEncryptionPromptPending?: boolean;
  remoteProviderRegistry?: RemoteProviderRegistrySettings;
  providers: RemoteProviderConfig[];
};

export type MutationFailureKind =
  | "validation"
  | "conflict"
  | "stale"
  | "uncertain"
  | "io";

/** Serializable failure returned by config mutation commands. */
export type MutationFailure = {
  kind: MutationFailureKind;
  message: string;
  /** Present for `conflict`: field paths such as `providers[kimi].envVars`. */
  fields?: string[];
  /** Present for `uncertain`: a compensating rollback also failed. */
  rollbackFailed?: boolean;
};

/** Authoritative config returned after a successful save. */
export type SaveConfigOutcome = {
  config: AppConfig;
  /** Post-commit side effects that failed; the config itself is committed. */
  warnings: string[];
};

export type WebhookEndpoint = {
  id: string;
  name?: string | null;
  url: string;
  timeoutSeconds: number;
  template?: string | null;
  enabled: boolean;
};

export type NotificationSettings = {
  toastEnabled: boolean;
  webhookEnabled: boolean;
  webhooks: WebhookEndpoint[];
  events: string[];
};

export type QuotaEventSeverity = "info" | "positive" | "warning" | "error";

export type QuotaEvent = {
  id: number;
  occurredAt: string;
  eventType: string;
  severity: QuotaEventSeverity | string;
  providerId?: string | null;
  providerName?: string | null;
  windowId?: string | null;
  windowLabel?: string | null;
  details?: Record<string, unknown> | null;
};

export type TestNotificationResult = {
  toast: TestChannelOutcome;
  webhooks: WebhookEndpointTestOutcome[];
};

export type WebhookEndpointTestOutcome = {
  id: string;
  label: string;
  status: "sent" | "skipped" | "failed" | string;
  detail?: string | null;
  statusCode?: number | null;
};

export type TestChannelOutcome = {
  status: "sent" | "skipped" | "failed" | string;
  detail?: string | null;
  statusCode?: number | null;
};

export type SecretStorageMode = "encrypted" | "plaintext";

export type ManagedSecretsEncryptionStatus = {
  storage: SecretStorageMode;
  promptPending: boolean;
  plaintextCount: number;
  encryptedCount: number;
};

export type AppUpdateSettings = {
  autoCheck: boolean;
};

export type LocalApiSettings = {
  enabled: boolean;
  bindTarget: LocalApiBindTarget;
  port: number;
};

export type LocalApiBindTarget =
  | { kind: "loopback" }
  // Kept so configurations created by the first v1.3.0 build still render.
  | { kind: "network-interface"; adapterId: string; includeLoopback?: boolean }
  | { kind: "network-interfaces"; adapterIds: string[]; includeLoopback?: boolean }
  | { kind: "all-network-interfaces"; includeLoopback?: boolean };

export type LocalApiNetworkInterface = {
  id: string;
  name: string;
  addresses: LocalApiNetworkAddress[];
  isPrivate: boolean;
};

export type LocalApiNetworkAddress = {
  address: string;
  scopeId?: number | null;
};

export type LocalApiStatus = {
  enabled: boolean;
  running: boolean;
  endpoints: string[];
  requiresAuth: boolean;
  tokenConfigured: boolean;
  error?: string | null;
};

export type LocalApiAccessToken = {
  token: string;
};

export type RemoteProviderRegistrySettings = {
  registryUrl?: string | null;
  providerProxyUrl?: string | null;
  autoUpdate: boolean;
  sources?: RemoteProviderRegistrySource[];
};

export type RemoteProviderRegistrySource = {
  id: string;
  name: string;
  url: string;
  providerProxyUrl?: string | null;
  autoUpdate?: boolean;
  enabled: boolean;
};

export type RemoteProviderCatalogEntry = {
  id: string;
  displayName: string;
  permissions?: string[];
  version?: string | null;
  description?: string | null;
  providerUrl: string;
  checksum?: string | null;
  installed: boolean;
  installedCount?: number;
  error?: string | null;
};

export type RemoteProviderCatalogResult = {
  entries: RemoteProviderCatalogEntry[];
  fromCache: boolean;
  cachedAt?: string | null;
  refreshError?: string | null;
};

export type RegistryMigrationTarget = {
  id: string;
  fromManifestUrl: string;
  manifestUrl: string;
  checksum: string;
};

export type RegistryMigrationFailure = {
  id: string;
  error: string;
};

export type RegistryMigrationResult = {
  migrated: string[];
  skipped: string[];
  failed: RegistryMigrationFailure[];
};

export type RemoteProviderManifestDefaultConfig = {
  name?: string | null;
  timeoutSeconds?: number | null;
  windowLabelOverrides?: Record<string, string>;
  visibleWindowIds?: string[];
  envVars?: Record<string, string>;
};

export type RemoteProviderParameter = {
  name: string;
  label?: string | null;
  kind?: "secret" | "string" | "number" | "select" | string | null;
  required?: boolean;
  defaultValue?: string | null;
  placeholder?: string | null;
  description?: string | null;
  options?: string[];
  helpUrl?: string | null;
  advanced?: boolean;
};

export type RemoteProviderManifest = {
  schemaVersion: number;
  id: string;
  displayName: string;
  version?: string | null;
  description?: string | null;
  minAppVersion?: string | null;
  runtime: string;
  entry: string;
  requiredEnvVars?: string[];
  output: string;
  permissions?: string[];
  defaultConfig?: RemoteProviderManifestDefaultConfig;
  parameters?: RemoteProviderParameter[];
  checksums?: {
    source?: string | null;
  };
};

export type TrayPopupPosition = {
  x: number;
  y: number;
};

export type TrayPopupSize = {
  width: number;
  height: number;
};

export type ConfigStorageInfo = {
  mode: "app-data" | "portable" | string;
  configPath: string;
  configDir: string;
  appDataConfigPath: string;
  portableConfigPath: string;
  portableMarkerPath: string;
};

export type ProviderConfig = RemoteProviderConfig;

export type ProxyKind = "none" | "system" | "http" | "socks5";

export type ProxyConfig = {
  kind: ProxyKind;
  url?: string | null;
};

export type ProxyTestErrorKind =
  | "noProxy"
  | "invalidTarget"
  | "invalidProxy"
  | "requestFailed"
  | "httpStatus";

export type ProxyTestResult = {
  success: boolean;
  statusCode?: number | null;
  elapsedMs: number;
  errorKind?: ProxyTestErrorKind | null;
};

export type ProviderInstallSource = {
  type: "registry" | "url" | "local";
  manifestId: string;
  registryId?: string | null;
  registryName?: string | null;
  registryUrl?: string | null;
};

export type RemoteProviderConfig = {
  id: string;
  name: string;
  enabled: boolean;
  kind: "remote";
  installSource?: ProviderInstallSource | null;
  version?: string | null;
  manifestUrl: string;
  sourceUrl: string;
  providerDir?: string | null;
  runtime: string;
  resolvedRuntime?: string | null;
  proxyUrl?: string | null;
  autoUpdate: boolean;
  updateIntervalSeconds: number;
  timeoutSeconds: number;
  trustedChecksum?: string | null;
  installedAt?: string | null;
  updatedAt?: string | null;
  lastCheckedAt?: string | null;
  windowLabelOverrides?: Record<string, string>;
  visibleWindowIds?: string[];
  showInTray?: boolean;
  notificationsEnabled?: boolean;
  showInScreenshot?: boolean;
  envVars?: Record<string, string>;
  setupState?: ProviderSetupState;
  setupLastTestedAt?: string | null;
};

export type ProviderSetupState = "pending" | "unverified" | "ready";

export type ProviderParameterSource =
  | "missing"
  | "managedLocalFile"
  | "secretFile"
  | "environment"
  | "externalFile"
  | "literal"
  | "default"
  | "advancedExpression";

export type ProviderSetupField = {
  name: string;
  label?: string | null;
  kind: "secret" | "string" | "number" | "select" | string;
  required: boolean;
  description?: string | null;
  placeholder?: string | null;
  options?: string[];
  helpUrl?: string | null;
  advanced?: boolean;
  value?: string | number | null;
  configured: boolean;
  source: ProviderParameterSource;
};

export type ProviderSetupDescriptor = {
  providerId: string;
  providerType: string;
  displayName: string;
  setupState: ProviderSetupState;
  fields: ProviderSetupField[];
  /** Names of configured env vars the manifest does not declare. */
  unknownEnvVars?: string[];
  hasUnknownEnvVars: boolean;
  canAutoDetect: boolean;
  /** Present only when the manifest declares an auth block: the sign-in and
   *  credential methods the setup page offers as one choice. */
  auth?: ProviderAuthSetup;
};

/** Text of an auth method as the manifest declares it. */
export type ProviderAuthText = {
  label?: string;
  description?: string;
  hint?: string;
  expiredHint?: string;
};

/** What the host knows right now about one auth method. Its `kind` always
 *  matches the method that carries it. */
export type ProviderAuthMethodState =
  | { kind: "session"; connected: boolean; needsReauth: boolean }
  | { kind: "file"; detected: boolean; expired: boolean; path: string }
  | { kind: "fields"; configured: boolean };

export type ProviderAuthMethod = {
  /** Stored in the method field when the user chooses this method. */
  id: string;
  kind: "session" | "file" | "fields";
  /** Default text from the manifest. */
  label: string;
  /** The one-line summary when there is no state to show. */
  description?: string;
  /** Session methods: shown while a device code is displayed and after a
   *  failed sign-in. */
  hint?: string;
  /** File methods: shown when the detected file's token has expired. */
  expiredHint?: string;
  /** Optional overrides keyed by app language ("en", "zh-CN"). */
  localized?: Record<string, ProviderAuthText>;
  /** Names of the setup fields this method owns. */
  fields: string[];
  /** Fields methods: any one of these makes the method usable. */
  requiredFields: string[];
  state: ProviderAuthMethodState;
};

export type ProviderAuthSetup = {
  /** Name of the select field that stores the chosen method. An empty value
   *  means nothing was chosen and the fallback order applies. */
  methodField: string;
  methods: ProviderAuthMethod[];
};

export type ProviderSignInAttempt = {
  attemptId: string;
  userCode: string;
  verificationUrl: string;
  intervalMs: number;
};

export type AdoptSecretResult = {
  descriptor: ProviderSetupDescriptor;
  adopted: boolean;
};

export type RevealSecretResult = {
  value: string;
};

export type SaveProviderSetupRequest = {
  providerId: string;
  displayName: string;
  values: Record<string, string | number | null>;
  secretUpdates: Record<string, string | null>;
};

export type ProviderSetupTestResult = {
  success: boolean;
  provider?: ProviderSnapshot | null;
  errorCategory?: ProviderErrorCategory | null;
};

export type ProviderErrorCategory =
  | "missingCredential"
  | "authentication"
  | "network"
  | "proxy"
  | "timeout"
  | "runtime"
  | "permission"
  | "providerOutput"
  | "unknown";
