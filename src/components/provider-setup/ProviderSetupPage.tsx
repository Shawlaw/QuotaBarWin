import { useEffect, useMemo, useRef, useState } from "react";
import {
  adoptParameterAsManagedSecret,
  copyManagedSecret,
  getConfig,
  getProviderSetup,
  openExternalLink,
  revealManagedSecret,
  saveProviderSetup,
  testProviderSetup,
} from "../../lib/api";
import { mutationMessage, type MutationResult } from "../../lib/configMutation";
import type { AppConfig } from "../../types";
import type {
  ProviderSetupDescriptor,
  ProviderSetupField,
  ProviderSetupTestResult,
} from "../../types";
import { useI18n } from "../../i18n";
import {
  derivedAuthMethodId,
  ProviderAuthSection,
  sessionStateOf,
  type SessionState,
} from "./ProviderAuthSection";

type SetupMutation = <T>(
  operation: () => Promise<{ config: AppConfig; result: T; warnings?: string[] }>
) => Promise<MutationResult<T>>;

type ProviderSetupPageProps = {
  providerId: string;
  onBack: () => void;
  onComplete: () => void;
  onConfigChanged: (testResult?: ProviderSetupTestResult) => Promise<void>;
  closeRequest: number;
  onRequestClose: () => void;
  /** App-owned single-flight mutation entry; classifies failures and
   * recovers from uncertain outcomes (config may have been committed). */
  runMutation?: SetupMutation;
  /** True while the app requires a config reload: all writes stay disabled. */
  blocked?: boolean;
};

type FieldValues = Record<string, string>;
type SecretUpdates = Record<string, string | null>;

function fieldLabel(field: ProviderSetupField): string {
  return field.label?.trim() || field.name;
}

function initialFieldValues(descriptor: ProviderSetupDescriptor): FieldValues {
  return Object.fromEntries(
    descriptor.fields
      .filter((field) => field.kind !== "secret")
      .map((field) => [
        field.name,
        typeof field.value === "number" ? String(field.value) : String(field.value ?? ""),
      ]),
  );
}

function isAdvanced(field: ProviderSetupField): boolean {
  if (field.kind === "secret") {
    return false;
  }
  return field.advanced === true || !field.required;
}

export function ProviderSetupPage({
  providerId,
  onBack,
  onComplete,
  onConfigChanged,
  closeRequest,
  onRequestClose,
  runMutation,
  blocked = false,
}: ProviderSetupPageProps) {
  const { t } = useI18n();
  const [descriptor, setDescriptor] = useState<ProviderSetupDescriptor | null>(null);
  const [displayName, setDisplayName] = useState("");
  const [values, setValues] = useState<FieldValues>({});
  const [secretUpdates, setSecretUpdates] = useState<SecretUpdates>({});
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [messageTone, setMessageTone] = useState<"info" | "error">("info");
  const [result, setResult] = useState<ProviderSetupTestResult | null>(null);
  const [sessionStates, setSessionStates] = useState<Record<string, SessionState>>({});
  const [isBusy, setIsBusy] = useState(false);
  const [adoptingField, setAdoptingField] = useState<string | null>(null);
  const [revealedSecrets, setRevealedSecrets] = useState<Record<string, string>>({});

  // A descriptor refresh means the authoritative field state changed; any
  // revealed plaintext is stale and must leave memory immediately.
  useEffect(() => {
    setRevealedSecrets({});
  }, [descriptor]);
  // The descriptor reports the stored sign-ins. Local copies let the method
  // choice react to a sign-in or a disconnect without reloading the page.
  useEffect(() => {
    setSessionStates({});
  }, [descriptor]);

  // A Provider whose manifest declares an auth block shows its
  // credential methods as one choice. The method field and the fields
  // each method owns are rendered by that block instead of the generic groups.
  const fieldsByName = useMemo(
    () => new Map(descriptor?.fields.map((field) => [field.name, field])),
    [descriptor],
  );
  // The choice is only offered while the manifest declares its method field and
  // at least one method; until then every field stays in the generic groups.
  const declaredAuth = descriptor?.providerId === providerId ? descriptor.auth : undefined;
  const auth = declaredAuth && declaredAuth.methods.length > 0 && fieldsByName.has(declaredAuth.methodField)
    ? declaredAuth
    : undefined;
  const authFieldNames = useMemo(
    () => new Set(auth ? [auth.methodField, ...auth.methods.flatMap((method) => method.fields)] : []),
    [auth],
  );
  const genericFields = useMemo(
    () => descriptor?.fields.filter((field) => !authFieldNames.has(field.name)) ?? [],
    [descriptor, authFieldNames],
  );
  // Required/non-advanced fields stay on the page; only fields the manifest
  // marks advanced (or optional) hide behind the disclosure.
  const visibleFields = useMemo(
    () => genericFields.filter((field) => field.kind !== "secret" && !isAdvanced(field)),
    [genericFields],
  );
  const advancedFields = useMemo(
    () => genericFields.filter((field) => field.kind !== "secret" && isAdvanced(field)),
    [genericFields],
  );
  const requiredCredentialFields = useMemo(
    () => genericFields.filter((field) => field.kind === "secret" && field.required),
    [genericFields],
  );
  const optionalCredentialFields = useMemo(
    () => genericFields.filter((field) => field.kind === "secret" && !field.required),
    [genericFields],
  );
  const hasAdvancedFields = advancedFields.length > 0;

  const authFields = useMemo(
    () => new Map(auth?.methods.map((method) => [
      method.id,
      method.fields.flatMap((name) => fieldsByName.get(name) ?? []),
    ]) ?? []),
    [auth, fieldsByName],
  );
  // The method shown as selected: the explicit choice while one is saved or
  // drafted, otherwise the one the fallback order currently settles on. A
  // derived choice is not written into the form until the user picks it.
  const authDraft = auth ? (values[auth.methodField] ?? "") : "";
  const selectedMethod: string | null = !auth
    ? null
    : auth.methods.some((method) => method.id === authDraft)
      ? authDraft
      : derivedAuthMethodId(auth, sessionStates);
  const [leaveTarget, setLeaveTarget] = useState<"back" | "close" | null>(null);
  // A close request is an event. The setup page can mount after a previous
  // settings navigation, so it must not treat that historic value as a new
  // request to leave the configuration flow.
  const handledCloseRequestRef = useRef(closeRequest);

  function showInfo(text: string) {
    setMessage(text);
    setMessageTone("info");
  }

  function showError(text: string) {
    setMessage(text);
    setMessageTone("error");
  }

  /** Whether a field is filled in, as saved or as drafted on this page. An
   *  explicit clear of a secret counts as not filled. */
  function fieldFilled(field: ProviderSetupField): boolean {
    if (field.kind === "secret") {
      const update = secretUpdates[field.name];
      return update === undefined ? field.configured : update !== null && update.trim().length > 0;
    }
    return (values[field.name] ?? "").trim().length > 0;
  }

  const hasUnsavedChanges = useMemo(() => {
    if (!descriptor) {
      return false;
    }
    return displayName !== descriptor.displayName
      || JSON.stringify(values) !== JSON.stringify(initialFieldValues(descriptor))
      || Object.keys(secretUpdates).length > 0;
  }, [descriptor, displayName, secretUpdates, values]);

  async function loadSetup() {
    setMessage(null);
    const next = await getProviderSetup(providerId);
    setDescriptor(next);
    setDisplayName(next.displayName);
    setValues(initialFieldValues(next));
    setSecretUpdates({});
  }

  useEffect(() => {
    void loadSetup().catch((error) => {
      showError(error instanceof Error ? error.message : t.providerSetup.saveFailed);
    });
    // The setup page is keyed by providerId, so a provider change intentionally resets all sensitive draft state.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [providerId]);

  useEffect(() => {
    if (closeRequest === 0 || closeRequest <= handledCloseRequestRef.current) {
      return;
    }
    handledCloseRequestRef.current = closeRequest;
    if (hasUnsavedChanges) {
      setLeaveTarget("close");
    } else {
      onRequestClose();
    }
  }, [closeRequest, hasUnsavedChanges, onRequestClose]);

  function validate(): string | null {
    if (!descriptor || !displayName.trim()) {
      return t.providerSetup.missingRequired(t.providerSetup.accountName);
    }
    for (const field of descriptor.fields) {
      const label = fieldLabel(field);
      if (field.kind === "secret") {
        const update = secretUpdates[field.name];
        if (update === null) {
          // Explicit clear is a valid save: it removes the binding and leaves
          // the Provider disabled until the credential is entered again.
          continue;
        }
        const configured = update === undefined ? field.configured : update.trim().length > 0;
        if (field.required && !configured) {
          return t.providerSetup.missingRequired(label);
        }
        continue;
      }
      const value = values[field.name] ?? "";
      if (field.required && !value.trim()) {
        return t.providerSetup.missingRequired(label);
      }
      if (field.kind === "number" && value.trim() && !Number.isFinite(Number(value))) {
        return t.providerSetup.invalidNumber(label);
      }
    }
    // Only an explicit choice is enforced here. An untouched page keeps the
    // fallback order and is judged by the test itself.
    const chosen = auth?.methods.find((method) => method.id === authDraft);
    if (chosen?.kind === "session" && !sessionStateOf(chosen, sessionStates).connected) {
      return t.providerSetup.auth.needSignIn;
    }
    if (chosen?.kind === "fields") {
      const required = chosen.requiredFields.flatMap((name) => fieldsByName.get(name) ?? []);
      // A method that names no required field is left to the Provider's own test.
      if (required.length > 0 && !required.some(fieldFilled)) {
        return t.providerSetup.auth.needFields(required.map(fieldLabel));
      }
    }
    return null;
  }

  /**
   * Runs a setup mutation through the App-owned wrapper when available.
   * Fallback (tests / browser preview): run the command and report success;
   * command errors propagate to the caller's catch — the legacy behavior.
   */
  async function runSetupMutation<T>(
    operation: () => Promise<{ config: AppConfig; result: T; warnings?: string[] }>,
  ): Promise<MutationResult<T>> {
    if (runMutation) {
      return runMutation(operation);
    }
    const envelope = await operation();
    return { status: "success", result: envelope.result, warnings: envelope.warnings ?? [] };
  }

  function mutationOutcomeMessage(result: MutationResult<unknown>): string {
    switch (result.status) {
      case "validation":
      case "conflict":
      case "stale":
      case "busy":
      case "blocked":
        return result.message;
      case "recovered":
        return t.settings.reloadedAfterUncertain;
      case "success":
        return "";
    }
  }

  async function save(runTest: boolean): Promise<boolean> {
    if (blocked) {
      showError(t.settings.reloadRequired);
      return false;
    }
    const validationError = validate();
    if (validationError || !descriptor) {
      showError(validationError ?? t.providerSetup.saveFailed);
      return false;
    }
    setIsBusy(true);
    setMessage(null);
    setResult(null);
    try {
      const serializedValues = Object.fromEntries(
        Object.entries(values).map(([name, value]) => {
          const field = descriptor.fields.find((candidate) => candidate.name === name);
          return [name, field?.kind === "number" && value.trim() ? Number(value) : value || null];
        }),
      );
      const request = {
        providerId,
        displayName: displayName.trim(),
        values: serializedValues,
        secretUpdates,
      };

      const saved = await runSetupMutation(async () => {
        const nextDescriptor = await saveProviderSetup(request);
        const config = await getConfig();
        return { config, result: nextDescriptor };
      });
      if (saved.status !== "success") {
        if (saved.status === "recovered") {
          await loadSetup();
        }
        showError(mutationOutcomeMessage(saved) || t.providerSetup.saveFailed);
        return false;
      }

      // The request is intentionally the only time this component holds a
      // secret. Immediately clear it before doing any follow-up work.
      setSecretUpdates({});
      // Sync the settings baseline (snapshot merge for the test result) and
      // reset this page from the authoritative state.
      await onConfigChanged();
      if (!runTest) {
        await loadSetup();
        return true;
      }

      const tested = await runSetupMutation(async () => {
        const testResult = await testProviderSetup(providerId);
        const config = await getConfig();
        return { config, result: testResult };
      });
      if (tested.status !== "success") {
        if (tested.status === "recovered") {
          await loadSetup();
        }
        showError(mutationOutcomeMessage(tested) || t.providerSetup.saveFailed);
        return false;
      }
      setResult(tested.result);
      await onConfigChanged(tested.result);
      await loadSetup();
      setMessage(
        tested.result.success
          ? t.providerSetup.testSucceeded
          : t.providerSetup.testFailedKeepSaved,
      );
      return true;
    } catch (error) {
      showError(error instanceof Error ? error.message : t.providerSetup.saveFailed);
      return false;
    } finally {
      setIsBusy(false);
    }
  }

  function requestLeave(target: "back" | "close") {
    if (hasUnsavedChanges) {
      setLeaveTarget(target);
      return;
    }
    if (target === "close") {
      onRequestClose();
    } else {
      onBack();
    }
  }

  async function saveAndLeave() {
    const target = leaveTarget;
    if (!target) {
      return;
    }
    if (await save(false)) {
      setLeaveTarget(null);
      if (target === "close") {
        onRequestClose();
      } else {
        onBack();
      }
    }
  }

  function updateSecret(field: ProviderSetupField, value: string) {
    setSecretUpdates((current) => {
      const next = { ...current };
      if (value.trim()) {
        next[field.name] = value;
      } else {
        delete next[field.name];
      }
      return next;
    });
  }

  function clearSecret(field: ProviderSetupField) {
    setSecretUpdates((current) => ({ ...current, [field.name]: null }));
  }

  function hideRevealedSecret(field: ProviderSetupField) {
    setRevealedSecrets((current) => {
      const next = { ...current };
      delete next[field.name];
      return next;
    });
  }

  async function revealSecret(field: ProviderSetupField) {
    if (isBusy || blocked) {
      return;
    }
    setIsBusy(true);
    setMessage(null);
    try {
      const outcome = await revealManagedSecret(providerId, field.name);
      setRevealedSecrets((current) => ({ ...current, [field.name]: outcome.value }));
    } catch (error) {
      showError(t.providerSetup.revealFailed(mutationMessage(error, "")));
    } finally {
      setIsBusy(false);
    }
  }

  async function copySecret(field: ProviderSetupField) {
    if (isBusy || blocked) {
      return;
    }
    setIsBusy(true);
    setMessage(null);
    try {
      await copyManagedSecret(providerId, field.name);
      showInfo(t.providerSetup.copied);
    } catch (error) {
      showError(t.providerSetup.copyFailed(mutationMessage(error, "")));
    } finally {
      setIsBusy(false);
    }
  }

  async function adoptSecret(field: ProviderSetupField) {
    if (isBusy || blocked) {
      return;
    }
    setIsBusy(true);
    setAdoptingField(field.name);
    setMessage(null);
    try {
      const outcome = await runSetupMutation(async () => {
        const result = await adoptParameterAsManagedSecret(providerId, field.name);
        // The adopt command does not return the config; fetch the
        // authoritative state so the wrapper can commit it.
        const config = await getConfig();
        return { config, result };
      });
      if (outcome.status !== "success") {
        if (outcome.status === "recovered") {
          await loadSetup();
        }
        showError(mutationOutcomeMessage(outcome) || t.providerSetup.adoptFailed(""));
        return;
      }
      // With the App wrapper the config commit already happened, so the next
      // settings save cannot write the old literal binding back. The fallback
      // path (tests / browser preview) syncs the parent the legacy way.
      if (!runMutation) {
        await onConfigChanged();
      }
      setDescriptor(outcome.result.descriptor);
      if (outcome.result.adopted) {
        showInfo(t.providerSetup.adopted);
      } else {
        setMessage(null);
      }
    } catch (error) {
      showError(t.providerSetup.adoptFailed(mutationMessage(error, "")));
    } finally {
      setAdoptingField(null);
      setIsBusy(false);
    }
  }

  function renderField(field: ProviderSetupField) {
    const label = fieldLabel(field);
    const required = field.required ? <span className="provider-setup__required">{t.providerSetup.required}</span> : null;
    const sourceConfigured = secretUpdates[field.name] === undefined
      ? field.configured
      : secretUpdates[field.name] !== null && (secretUpdates[field.name]?.trim().length ?? 0) > 0;
    const credentialSourceHint = field.configured && field.source !== "managedLocalFile"
      ? t.providerSetup.credentialSource(t.providerSetup.credentialSourceType(field.source))
      : null;
    // Action buttons must not live inside a <label>: the label's implicit
    // control is its first labelable descendant (the Clear button), which
    // pollutes that button's accessible name with the whole field text and
    // forwards title clicks to it. Use a plain wrapper and associate the
    // title with the control through htmlFor/id instead.
    const inputId = `provider-setup-input-${providerId.replace(/\s+/g, "-")}-${field.name}`;
    return (
      <div className="provider-setup__field" key={field.name}>
        <label className="provider-setup__field-title" htmlFor={inputId}>
          <span>{label}</span> {required}
        </label>
        {field.kind === "secret" ? (
          <>
            <div className="provider-setup__secret-status">
              <span>{sourceConfigured ? t.providerSetup.configured : t.providerSetup.notConfigured}</span>
              {field.configured ? (
                <button type="button" className="button-ghost" onClick={() => clearSecret(field)}>
                  {t.providerSetup.clearSecret}
                </button>
              ) : null}
            </div>
            <span className="settings-hint">
              {t.providerSetup.managedSecretHint(providerId, field.name)}
            </span>
            {credentialSourceHint ? <span className="settings-hint">{credentialSourceHint}</span> : null}
            {field.configured && field.source === "literal" ? (
              <div className="provider-setup__actions">
                <button
                  type="button"
                  className="button-secondary button-compact"
                  disabled={isBusy}
                  data-testid={`adopt-secret-${field.name}`}
                  onClick={() => void adoptSecret(field)}
                >
                  {adoptingField === field.name
                    ? t.providerSetup.adopting
                    : t.providerSetup.adoptSecret}
                </button>
                <span className="settings-hint">{t.providerSetup.adoptHint}</span>
              </div>
            ) : null}
            {field.configured && field.source === "managedLocalFile" ? (
              <div className="provider-setup__actions">
                {revealedSecrets[field.name] !== undefined ? (
                  <>
                    <code data-testid={`revealed-secret-${field.name}`}>
                      {revealedSecrets[field.name]}
                    </code>
                    <button
                      type="button"
                      className="button-ghost"
                      onClick={() => hideRevealedSecret(field)}
                    >
                      {t.providerSetup.hideSecret}
                    </button>
                  </>
                ) : (
                  <>
                    <button
                      type="button"
                      className="button-secondary button-compact"
                      disabled={isBusy}
                      data-testid={`reveal-secret-${field.name}`}
                      onClick={() => void revealSecret(field)}
                    >
                      {t.providerSetup.revealSecret}
                    </button>
                  </>
                )}
                <button
                  type="button"
                  className="button-secondary button-compact"
                  disabled={isBusy}
                  data-testid={`copy-secret-${field.name}`}
                  onClick={() => void copySecret(field)}
                >
                  {t.providerSetup.copySecret}
                </button>
              </div>
            ) : null}
            {field.configured ? <span className="settings-hint">{t.providerSetup.existingCredentialHint}</span> : null}
            <input
              type="password"
              autoComplete="new-password"
              id={inputId}
              value={secretUpdates[field.name] ?? ""}
              placeholder={field.placeholder ?? (field.configured ? t.providerSetup.replaceSecret : t.providerSetup.enterSecret)}
              onChange={(event) => updateSecret(field, event.currentTarget.value)}
              aria-label={label}
            />
          </>
        ) : field.kind === "select" ? (
          <select
            id={inputId}
            value={values[field.name] ?? ""}
            onChange={(event) => {
              const value = event.currentTarget.value;
              setValues((current) => ({ ...current, [field.name]: value }));
            }}
            aria-label={label}
          >
            {!field.required ? <option value="">—</option> : null}
            {field.options?.map((option) => <option key={option} value={option}>{option}</option>)}
          </select>
        ) : (
          <input
            type={field.kind === "number" ? "number" : "text"}
            id={inputId}
            value={values[field.name] ?? ""}
            placeholder={field.placeholder ?? undefined}
            onChange={(event) => {
              const value = event.currentTarget.value;
              setValues((current) => ({ ...current, [field.name]: value }));
            }}
            aria-label={label}
          />
        )}
        {field.description ? <span className="settings-hint">{field.description}</span> : null}
        {field.helpUrl ? (
          <a
            href={field.helpUrl}
            target="_blank"
            rel="noreferrer"
            onClick={(event) => {
              // The WebView does not route target="_blank" to the system
              // browser, so guide links go through the external-link command.
              event.preventDefault();
              void openExternalLink(field.helpUrl ?? "");
            }}
          >
            {t.providerSetup.openGuide}
          </a>
        ) : null}
      </div>
    );
  }

  if (!descriptor) {
    return <section className="provider-subpage" data-testid="provider-setup-page">{message ?? t.settings.loading}</section>;
  }

  const primaryLabel = t.providerSetup.saveAndTest;

  // One status block, in the same column as the form, for everything the page
  // has to say: the outcome of the last test, or a message from an action.
  const statusPanel = result?.success
    ? {
        tone: "success" as const,
        title: t.providerSetup.providerPreview(result.provider?.windows.length ?? 0),
        detail: message ?? null,
      }
    : result
      ? {
          tone: "error" as const,
          title: message ?? t.providerSetup.testFailedKeepSaved,
          detail: result.errorCategory ? t.providerSetup.errorCategory(result.errorCategory) : null,
        }
      : message
        ? { tone: messageTone, title: message, detail: null }
        : null;

  return (
    <section className="provider-subpage provider-setup" data-testid="provider-setup-page">
      <div className="settings-section-title provider-subpage__title provider-setup__header">
        <div className="provider-setup__heading">
          <h3>{t.providerSetup.title(descriptor.displayName)}</h3>
          <span className={`provider-setup__state provider-setup__state--${descriptor.setupState}`}>
            {descriptor.setupState === "ready"
              ? t.providerSetup.stateReady
              : descriptor.setupState === "unverified"
                ? t.providerSetup.stateUnverified
                : t.providerSetup.statePending}
          </span>
        </div>
        <button type="button" className="button-secondary" onClick={() => requestLeave("back")} disabled={isBusy}>
          {t.providerSetup.back}
        </button>
      </div>
      <div className="provider-setup__form">
        <div className="provider-setup__field">
          <label className="provider-setup__field-title" htmlFor="provider-setup-account-name">
            <span>{t.providerSetup.accountName}</span>
            <span className="provider-setup__required">{t.providerSetup.required}</span>
          </label>
          <input
            id="provider-setup-account-name"
            value={displayName}
            onChange={(event) => setDisplayName(event.currentTarget.value)}
            aria-label={t.providerSetup.accountName}
          />
        </div>
        {auth && selectedMethod ? (
          <ProviderAuthSection
            key={providerId}
            providerId={providerId}
            auth={auth}
            selected={selectedMethod}
            onSelect={(methodId) => {
              // A problem reported for the previous choice no longer applies.
              setMessage(null);
              setValues((current) => ({ ...current, [auth.methodField]: methodId }));
            }}
            sessionStates={sessionStates}
            onSessionStateChange={(methodId, next) => {
              setSessionStates((current) => ({ ...current, [methodId]: next }));
            }}
            fieldsFor={(method) => authFields.get(method.id) ?? []}
            renderField={renderField}
            disabled={isBusy || blocked}
          />
        ) : null}
        {requiredCredentialFields.map(renderField)}
        {optionalCredentialFields.length > 0 ? (
          <details className="provider-setup__optional-group">
            <summary>
              {t.providerSetup.optionalCredentials(optionalCredentialFields.length)}
            </summary>
            {optionalCredentialFields.map(renderField)}
          </details>
        ) : null}
        {(descriptor.unknownEnvVars?.length ?? 0) > 0 ? (
          <div className="provider-setup__unknown-vars" data-testid="provider-setup-unknown-vars">
            <span>{t.providerSetup.unknownEnvVars}</span>
            <code>{descriptor.unknownEnvVars?.join(", ")}</code>
            <span className="settings-hint">{t.providerSetup.unknownEnvVarsHint}</span>
          </div>
        ) : null}
        {/* Required fields render inline; only advanced/optional ones hide
            behind the disclosure, which grows the panel in place instead of
            pushing a separate toggle button down the page. The fields render
            only while open so a collapsed panel holds no focusable inputs. */}
        {visibleFields.map(renderField)}
        {hasAdvancedFields ? (
          <details
            className="provider-setup__advanced"
            open={showAdvanced}
            onToggle={(event) => setShowAdvanced(event.currentTarget.open)}
          >
            <summary>{t.providerSetup.advancedSettings}</summary>
            {showAdvanced ? (
              <div className="provider-setup__advanced-fields">
                {advancedFields.map(renderField)}
              </div>
            ) : null}
          </details>
        ) : null}
      </div>
      {statusPanel ? (
        <div
          className={`provider-setup__status provider-setup__status--${statusPanel.tone}`}
          role="status"
          aria-live="polite"
          data-testid="provider-setup-status"
        >
          <span className="provider-setup__status-title">{statusPanel.title}</span>
          {statusPanel.detail ? <span className="provider-setup__status-detail">{statusPanel.detail}</span> : null}
        </div>
      ) : null}
      <div className="settings-actions provider-setup__actions">
        <button type="button" className="button-secondary" onClick={() => void save(false)} disabled={isBusy}>
          {t.providerSetup.saveWithoutTesting}
        </button>
        <button type="button" className="button-primary" onClick={() => void save(true)} disabled={isBusy}>
          {isBusy ? t.providerSetup.testing : primaryLabel}
        </button>
        {result?.success ? (
          <button type="button" onClick={onComplete}>{t.providerSetup.complete}</button>
        ) : null}
      </div>
      {leaveTarget ? (
        <div className="dialog-overlay" role="presentation">
          <section className="dialog" role="dialog" aria-modal="true" aria-labelledby="provider-setup-unsaved-title">
            <h3 id="provider-setup-unsaved-title">{t.settings.unsavedChangesTitle}</h3>
            <p>{t.settings.unsavedChangesPrompt}</p>
            <div className="dialog-actions">
              <button type="button" className="button-secondary" onClick={() => setLeaveTarget(null)}>
                {t.settings.cancel}
              </button>
              <button
                type="button"
                className="button-danger"
                onClick={() => {
                  const target = leaveTarget;
                  setSecretUpdates({});
                  setLeaveTarget(null);
                  if (target === "close") {
                    onRequestClose();
                  } else {
                    onBack();
                  }
                }}
              >
                {t.settings.discardChanges}
              </button>
              <button type="button" onClick={() => void saveAndLeave()} disabled={isBusy}>
                {t.settings.saveAndContinue}
              </button>
            </div>
          </section>
        </div>
      ) : null}
    </section>
  );
}
