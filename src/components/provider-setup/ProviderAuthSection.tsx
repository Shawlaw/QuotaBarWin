import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useI18n } from "../../i18n";
import type { ResolvedLanguage } from "../../i18n/catalog";
import {
  cancelProviderSignIn,
  disconnectProviderSignIn,
  getProviderSetup,
  openExternalLink,
  pollProviderSignIn,
  startProviderSignIn,
} from "../../lib/api";
import type {
  ProviderAuthMethod,
  ProviderAuthMethodState,
  ProviderAuthSetup,
  ProviderSignInAttempt,
  ProviderSetupField,
} from "../../types";

/** The connection of one sign-in method, as the page tracks it live between
 *  descriptor reloads. */
export type SessionState = { connected: boolean; needsReauth: boolean };

type ActiveAttempt = {
  response: Promise<ProviderSignInAttempt>;
  timer?: number;
  pendingPoll?: Promise<boolean>;
};

type SignInError =
  | "signInFailed"
  | "cancelFailed"
  | "disconnectFailed"
  | "refreshFailed"
  | "browserFailed"
  | "copyFailed";

type DeclaredState<K extends ProviderAuthMethod["kind"]> = Extract<ProviderAuthMethodState, { kind: K }>;

/** What the user needs in the browser while a sign-in is pending. */
type DeviceCode = Pick<ProviderSignInAttempt, "userCode" | "verificationUrl" | "intervalMs">;

const notConnected: SessionState = { connected: false, needsReauth: false };

/** The state of the kind a method declares; `null` when the descriptor does
 *  not carry one of that kind. */
function declaredState<K extends ProviderAuthMethod["kind"]>(
  method: ProviderAuthMethod,
  kind: K,
): DeclaredState<K> | null {
  return method.state.kind === kind ? (method.state as DeclaredState<K>) : null;
}

/** The connection of a session method: the live copy the page keeps first,
 *  the state the descriptor reported otherwise. */
export function sessionStateOf(
  method: ProviderAuthMethod,
  sessionStates: Readonly<Record<string, SessionState>>,
): SessionState {
  return sessionStates[method.id] ?? declaredState(method, "session") ?? notConnected;
}

function fileStateOf(method: ProviderAuthMethod): DeclaredState<"file"> {
  return declaredState(method, "file") ?? { kind: "file", detected: false, expired: false, path: "" };
}

/**
 * The method shown as selected while nothing was chosen explicitly. It mirrors
 * the order the host falls back on: a stored or expired sign-in, configured
 * fields, a detected file, and only then whatever the manifest lists first.
 * With nothing usable at all a sign-in is suggested instead of a file that
 * does not exist.
 */
export function derivedAuthMethodId(
  auth: ProviderAuthSetup,
  sessionStates: Readonly<Record<string, SessionState>> = {},
): string | null {
  const { methods } = auth;
  return (
    methods.find((method) => {
      if (method.kind !== "session") return false;
      const { connected, needsReauth } = sessionStateOf(method, sessionStates);
      return connected || needsReauth;
    })?.id
    ?? methods.find((method) => method.kind === "fields" && declaredState(method, "fields")?.configured)?.id
    ?? methods.find((method) => method.kind === "file" && declaredState(method, "file")?.detected)?.id
    ?? methods.find((method) => method.kind === "session")?.id
    ?? methods[0]?.id
    ?? null
  );
}

/** The text of one method in the app language: the manifest's override for
 *  that language first, field by field, and the plain manifest text otherwise. */
type MethodText = { label: string; description?: string; hint?: string; expiredHint?: string };

function methodText(method: ProviderAuthMethod, language: ResolvedLanguage): MethodText {
  const localized = method.localized?.[language];
  return {
    label: localized?.label ?? method.label,
    description: localized?.description ?? method.description,
    hint: localized?.hint ?? method.hint,
    expiredHint: localized?.expiredHint ?? method.expiredHint,
  };
}

function cancelAttempt(providerId: string, attempt: ActiveAttempt): Promise<void> {
  return attempt.response.then(
    ({ attemptId }) => cancelProviderSignIn(providerId, attemptId),
    // A rejected start has no attempt ID to cancel.
    () => undefined,
  );
}

/**
 * Device-code controls for one sign-in method. The setup page owns the
 * connection state so it can show it next to the method choice and check what
 * the user selected; this component only reports what changed.
 */
function SessionSignInPanel({
  providerId,
  methodId,
  hint,
  connection,
  onConnectionChange,
  disabled,
}: {
  providerId: string;
  methodId: string;
  /** Manifest text shown with the device code and after a failed sign-in. */
  hint?: string;
  connection: SessionState;
  onConnectionChange: (next: SessionState) => void;
  disabled: boolean;
}) {
  const { t } = useI18n();
  const copy = t.providerSetup.signIn;
  const [phase, setPhase] = useState<"idle" | "starting" | "waiting" | "canceling" | "updating">("idle");
  const [deviceCode, setDeviceCode] = useState<DeviceCode | null>(null);
  const [error, setError] = useState<SignInError | null>(null);
  /** A poll request is in flight; the waiting line then says so. */
  const [checking, setChecking] = useState(false);
  const [copied, setCopied] = useState(false);
  // A destructive step waits for the dialog: ending a sign-in that may
  // already have been completed, or dropping a stored session.
  const [confirm, setConfirm] = useState<"cancel" | "disconnect" | null>(null);
  const activeAttempt = useRef<ActiveAttempt | null>(null);
  const mounted = useRef(false);
  const copiedTimer = useRef<number | null>(null);

  const stopPolling = useCallback(() => {
    const attempt = activeAttempt.current;
    activeAttempt.current = null;
    window.clearTimeout(attempt?.timer);
    return attempt;
  }, []);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      window.clearTimeout(copiedTimer.current ?? undefined);
      const attempt = stopPolling();
      if (attempt) {
        void cancelAttempt(providerId, attempt).catch(() => undefined);
      }
    };
  }, [providerId, stopPolling]);

  // The stored sign-in is independent of the setup form. Only its status is
  // reloaded, so unsaved account and field edits stay in place.
  async function refreshConnection(confirmedConnected: boolean) {
    if (!mounted.current) return;
    onConnectionChange({ connected: confirmedConnected, needsReauth: false });
    try {
      const next = await getProviderSetup(providerId);
      const state = next.providerId === providerId
        ? next.auth?.methods.find((method) => method.id === methodId)?.state
        : undefined;
      if (mounted.current && state?.kind === "session") {
        onConnectionChange({ connected: state.connected, needsReauth: state.needsReauth });
      }
    } catch {
      if (mounted.current) setError("refreshFailed");
    }
  }

  function schedulePoll(attempt: ActiveAttempt, signIn: ProviderSignInAttempt) {
    attempt.timer = window.setTimeout(() => {
      void poll(attempt, signIn);
    }, signIn.intervalMs);
  }

  async function poll(attempt: ActiveAttempt, signIn: ProviderSignInAttempt) {
    if (activeAttempt.current !== attempt) return;
    let persisted: boolean;
    setChecking(true);
    try {
      attempt.pendingPoll = pollProviderSignIn(providerId, signIn.attemptId);
      persisted = await attempt.pendingPoll;
    } catch {
      if (activeAttempt.current !== attempt) return;
      stopPolling();
      setDeviceCode(null);
      setError("signInFailed");
      setPhase("updating");
      await cancelAttempt(providerId, attempt).catch(() => undefined);
      if (mounted.current) setPhase("idle");
      return;
    } finally {
      attempt.pendingPoll = undefined;
      if (mounted.current) setChecking(false);
    }

    if (activeAttempt.current !== attempt) return;
    if (!persisted) {
      schedulePoll(attempt, signIn);
      return;
    }
    stopPolling();
    setDeviceCode(null);
    setError(null);
    // Authorization completed, so a dialog about ending it no longer applies.
    setConfirm(null);
    setPhase("updating");
    await refreshConnection(true);
    if (mounted.current) setPhase("idle");
  }

  async function start() {
    setError(null);
    setPhase("starting");
    const attempt = { response: startProviderSignIn(providerId) };
    activeAttempt.current = attempt;
    try {
      const signIn = await attempt.response;
      if (activeAttempt.current !== attempt) return;
      setDeviceCode({
        userCode: signIn.userCode,
        verificationUrl: signIn.verificationUrl,
        intervalMs: signIn.intervalMs,
      });
      setCopied(false);
      setPhase("waiting");
      schedulePoll(attempt, signIn);
    } catch {
      if (activeAttempt.current !== attempt) return;
      stopPolling();
      setError("signInFailed");
      setPhase("idle");
    }
  }

  /** Copies the device code for the verification page. The code is short
   *  lived and only useful together with this sign-in, so the regular
   *  clipboard is fine. */
  function copyCode(code: string) {
    setError(null);
    if (!navigator.clipboard?.writeText) {
      setError("copyFailed");
      return;
    }
    void navigator.clipboard.writeText(code).then(
      () => {
        if (!mounted.current) return;
        setCopied(true);
        window.clearTimeout(copiedTimer.current ?? undefined);
        copiedTimer.current = window.setTimeout(() => {
          copiedTimer.current = null;
          if (mounted.current) setCopied(false);
        }, 2000);
      },
      () => {
        if (mounted.current) setError("copyFailed");
      },
    );
  }

  async function cancel() {
    setConfirm(null);
    const attempt = stopPolling();
    if (!attempt) return;
    setDeviceCode(null);
    setError(null);
    setPhase("canceling");
    // A poll may already be in flight. Cancel immediately, then account for
    // authorization that was persisted just before cancellation took effect.
    const [canceled, pollResult] = await Promise.allSettled([
      cancelAttempt(providerId, attempt),
      attempt.pendingPoll,
    ]);
    if (!mounted.current) return;
    if (pollResult.status === "fulfilled" && pollResult.value) {
      await refreshConnection(true);
    }
    if (mounted.current) {
      if (canceled.status === "rejected") setError("cancelFailed");
      setPhase("idle");
    }
  }

  async function disconnect() {
    setConfirm(null);
    setError(null);
    setPhase("updating");
    try {
      await disconnectProviderSignIn(providerId);
      await refreshConnection(false);
    } catch {
      if (mounted.current) setError("disconnectFailed");
    } finally {
      if (mounted.current) setPhase("idle");
    }
  }

  async function openVerificationPage(url: string) {
    const attempt = activeAttempt.current;
    setError(null);
    try {
      await openExternalLink(url);
    } catch {
      if (activeAttempt.current === attempt) setError("browserFailed");
    }
  }

  const { connected, needsReauth } = connection;
  const connectLabel = connected || needsReauth ? copy.signInAgain : copy.connect;
  const pollSeconds = deviceCode ? Math.max(1, Math.round(deviceCode.intervalMs / 1000)) : 0;
  const dialogId = `provider-sign-in-dialog-${providerId.replace(/\s+/g, "-")}-${methodId.replace(/\s+/g, "-")}`;

  return (
    <div className="provider-setup__sign-in">
      {deviceCode ? (
        <>
          <div className="provider-setup__device-code">
            <span>{copy.deviceCode} <code>{deviceCode.userCode}</code></span>
            <button
              type="button"
              className="button-secondary button-compact"
              data-testid="provider-sign-in-copy-code"
              onClick={() => copyCode(deviceCode.userCode)}
            >
              {copied ? copy.copied : copy.copyDeviceCode}
            </button>
          </div>
          <a
            href={deviceCode.verificationUrl}
            target="_blank"
            rel="noreferrer"
            onClick={(event) => {
              event.preventDefault();
              void openVerificationPage(deviceCode.verificationUrl);
            }}
          >
            {copy.openVerificationPage}
          </a>
          <span className="settings-hint">{copy.waiting}</span>
          {phase === "waiting" ? (
            <span role="status" className="settings-hint provider-setup__polling">
              <span className="provider-setup__poll-dot" aria-hidden="true" />
              {checking ? copy.checking : copy.polling(pollSeconds)}
            </span>
          ) : null}
        </>
      ) : null}
      {hint && (deviceCode || error === "signInFailed") ? <span className="settings-hint">{hint}</span> : null}
      {phase === "idle" ? (
        <div className="provider-setup__actions">
          <button type="button" className="button-secondary button-compact" disabled={disabled} onClick={() => void start()}>
            {connectLabel}
          </button>
          {connected || needsReauth ? (
            <button
              type="button"
              className="button-secondary button-compact"
              data-testid="provider-sign-in-disconnect"
              disabled={disabled}
              onClick={() => setConfirm("disconnect")}
            >
              {copy.disconnect}
            </button>
          ) : null}
        </div>
      ) : phase === "starting" || phase === "waiting" ? (
        <div className="provider-setup__actions">
          {phase === "starting" ? <span role="status" className="settings-hint">{copy.starting}</span> : null}
          <button
            type="button"
            className="button-secondary button-compact"
            data-testid="provider-sign-in-cancel"
            onClick={() => setConfirm("cancel")}
          >
            {copy.cancel}
          </button>
        </div>
      ) : (
        <span role="status" className="settings-hint">{phase === "canceling" ? copy.canceling : copy.updating}</span>
      )}
      {error ? <span className="settings-message" role="alert">{copy[error]}</span> : null}
      {confirm ? (
        <div className="dialog-overlay" role="presentation">
          <section
            className="dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby={`${dialogId}-title`}
            aria-describedby={`${dialogId}-body`}
          >
            <h3 id={`${dialogId}-title`}>
              {confirm === "cancel" ? copy.cancelConfirmTitle : copy.disconnectConfirmTitle}
            </h3>
            <p id={`${dialogId}-body`}>
              {confirm === "cancel" ? copy.cancelConfirm : copy.disconnectConfirm}
            </p>
            <div className="dialog-actions">
              <button type="button" className="button-secondary" onClick={() => setConfirm(null)}>
                {t.settings.cancel}
              </button>
              <button
                type="button"
                className="button-danger"
                data-testid="confirm-provider-sign-in-action"
                onClick={() => {
                  const action = confirm;
                  setConfirm(null);
                  if (action === "cancel") {
                    void cancel();
                  } else {
                    void disconnect();
                  }
                }}
              >
                {confirm === "cancel" ? copy.cancel : copy.disconnect}
              </button>
            </div>
          </section>
        </div>
      ) : null}
    </div>
  );
}

/**
 * The auth methods a manifest declares, as one mutually exclusive choice. Each
 * card shows its own state in one line and opens its controls only while it is
 * selected, so the methods stay parallel and the page stays short.
 */
export function ProviderAuthSection({
  providerId,
  auth,
  selected,
  onSelect,
  sessionStates,
  onSessionStateChange,
  fieldsFor,
  renderField,
  disabled,
}: {
  providerId: string;
  auth: ProviderAuthSetup;
  /** The method shown as selected: the explicit choice while one is saved or
   *  drafted, otherwise the derived one. */
  selected: string;
  onSelect: (methodId: string) => void;
  /** Live connections of the session methods, keyed by method id. */
  sessionStates: Readonly<Record<string, SessionState>>;
  onSessionStateChange: (methodId: string, next: SessionState) => void;
  /** The setup fields a method owns. */
  fieldsFor: (method: ProviderAuthMethod) => ProviderSetupField[];
  renderField: (field: ProviderSetupField) => ReactNode;
  disabled: boolean;
}) {
  const { t, language } = useI18n();
  const copy = t.providerSetup.auth;
  const radioName = `provider-setup-credential-source-${providerId.replace(/\s+/g, "-")}`;

  /** One line under the label: what the host knows about the method, or the
   *  manifest's description while there is no state to show. */
  function summary(method: ProviderAuthMethod, text: MethodText): string | undefined {
    switch (method.kind) {
      case "session": {
        const state = sessionStateOf(method, sessionStates);
        if (state.needsReauth) return copy.needsReauth;
        return state.connected
          ? (selected === method.id ? copy.connected : copy.connectedUnused)
          : text.description;
      }
      case "file": {
        const state = fileStateOf(method);
        // While the file is missing the manifest's description usually says
        // where it comes from; the generic line is the fallback.
        if (!state.detected) return text.description ?? copy.fileMissing(state.path);
        return selected === method.id ? copy.fileDetectedInUse(state.path) : copy.fileDetected(state.path);
      }
      case "fields":
        return text.description;
    }
  }

  /** The controls of a selected method. */
  function content(method: ProviderAuthMethod, text: MethodText): ReactNode {
    switch (method.kind) {
      case "session":
        return (
          <SessionSignInPanel
            key={method.id}
            providerId={providerId}
            methodId={method.id}
            hint={text.hint}
            connection={sessionStateOf(method, sessionStates)}
            onConnectionChange={(next) => onSessionStateChange(method.id, next)}
            disabled={disabled}
          />
        );
      case "file":
        return fileStateOf(method).expired && text.expiredHint
          ? <span className="settings-hint">{text.expiredHint}</span>
          : null;
      case "fields": {
        const fields = fieldsFor(method);
        return fields.length > 0
          ? <div className="provider-setup__method-fields">{fields.map(renderField)}</div>
          : null;
      }
    }
  }

  return (
    <fieldset className="provider-setup__sources" data-testid="provider-setup-credential-sources">
      <legend className="provider-setup__field-title">{copy.title}</legend>
      {auth.methods.map((method) => {
        const text = methodText(method, language);
        const active = selected === method.id;
        const labelId = `${radioName}-${method.id}`;
        const line = summary(method, text);
        const controls = active ? content(method, text) : null;
        return (
          <div
            key={method.id}
            className={`provider-setup__source${active ? " provider-setup__source--selected" : ""}`}
            data-testid={`provider-setup-source-${method.id}`}
            data-selected={active ? "true" : "false"}
          >
            <label className="provider-setup__source-option">
              <input
                type="radio"
                name={radioName}
                value={method.id}
                aria-labelledby={labelId}
                checked={active}
                onChange={() => onSelect(method.id)}
                disabled={disabled}
              />
              <span className="provider-setup__source-text">
                <span className="provider-setup__source-label" id={labelId}>{text.label}</span>
                {line ? <span className="settings-hint">{line}</span> : null}
              </span>
            </label>
            {controls ? <div className="provider-setup__source-body">{controls}</div> : null}
          </div>
        );
      })}
    </fieldset>
  );
}
