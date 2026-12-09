import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { I18nProvider } from "../../i18n";
import { ProviderSetupPage } from "./ProviderSetupPage";
import type {
  ProviderAuthMethod,
  ProviderAuthMethodState,
  ProviderAuthSetup,
  ProviderSetupDescriptor,
  ProviderSetupField,
} from "../../types";

const apiMocks = vi.hoisted(() => ({
  adoptParameterAsManagedSecret: vi.fn(),
  cancelProviderSignIn: vi.fn(async () => undefined),
  copyManagedSecret: vi.fn(),
  disconnectProviderSignIn: vi.fn(async () => undefined),
  getConfig: vi.fn(async () => ({ providers: [] }) as never),
  getProviderSetup: vi.fn(),
  openExternalLink: vi.fn(async () => undefined),
  pollProviderSignIn: vi.fn(),
  revealManagedSecret: vi.fn(),
  saveProviderSetup: vi.fn(),
  startProviderSignIn: vi.fn(),
  testProviderSetup: vi.fn(),
}));

vi.mock("../../lib/api", () => apiMocks);

const descriptor: ProviderSetupDescriptor = {
  providerId: "kimi-work",
  providerType: "kimi-coding",
  displayName: "Kimi work",
  setupState: "pending",
  hasUnknownEnvVars: false,
  canAutoDetect: false,
  fields: [
    {
      name: "API_KEY",
      label: "API key",
      kind: "secret",
      required: true,
      configured: true,
      source: "managedLocalFile",
    },
    {
      name: "REGION",
      label: "Region",
      kind: "string",
      required: true,
      value: "CN",
      configured: true,
      source: "literal",
    },
    {
      name: "RETRIES",
      label: "Retries",
      kind: "number",
      required: false,
      value: 3,
      configured: true,
      source: "literal",
      advanced: true,
    },
    {
      name: "MODE",
      label: "Mode",
      kind: "select",
      required: false,
      options: ["fast", "safe"],
      value: "safe",
      configured: true,
      source: "literal",
      advanced: true,
    },
  ],
};

afterEach(() => {
  vi.clearAllMocks();
});

function renderPage(
  setupDescriptor: ProviderSetupDescriptor = descriptor,
  navigation: {
    closeRequest?: number;
    onRequestClose?: () => void;
  } = {},
  language: "en" | "zh-CN" = "en",
) {
  const onConfigChanged = vi.fn(async () => undefined);
  const onComplete = vi.fn();
  const onBack = vi.fn();
  const onRequestClose = navigation.onRequestClose ?? vi.fn();
  apiMocks.getProviderSetup.mockResolvedValue(setupDescriptor);
  apiMocks.saveProviderSetup.mockResolvedValue({ ...setupDescriptor, setupState: "unverified" });
  apiMocks.testProviderSetup.mockResolvedValue({
    success: true,
    provider: { windows: [{ id: "daily" }] },
  });
  const view = render(
    <I18nProvider language={language}>
      <ProviderSetupPage
        providerId={setupDescriptor.providerId}
        onBack={onBack}
        onComplete={onComplete}
        onConfigChanged={onConfigChanged}
        closeRequest={navigation.closeRequest ?? 0}
        onRequestClose={onRequestClose}
      />
    </I18nProvider>,
  );
  return { onBack, onComplete, onConfigChanged, onRequestClose, unmount: view.unmount };
}

test("provider setup opens field guide links through the external browser", async () => {
  const openExternalLinkMock = vi.mocked(apiMocks.openExternalLink);
  const withGuide: ProviderSetupDescriptor = {
    ...descriptor,
    fields: descriptor.fields.map((field) =>
      field.name === "API_KEY"
        ? { ...field, helpUrl: "https://platform.example.com/api-keys" }
        : field,
    ),
  };

  renderPage(withGuide);
  const guide = await screen.findByRole("link", { name: "View guide" });
  fireEvent.click(guide);

  expect(openExternalLinkMock).toHaveBeenCalledWith("https://platform.example.com/api-keys");
});

test("provider setup renders structured fields without echoing configured secret", async () => {
  renderPage();

  expect(await screen.findByTestId("provider-setup-page")).toBeInTheDocument();
  expect(screen.getByLabelText("API key")).toHaveValue("");
  expect(screen.getByText("Configured")).toBeInTheDocument();
  expect(screen.getByText("After you save, QuotaBarWin creates an isolated local file for this Provider instance at <config folder>\\secrets\\providers\\kimi-work\\API_KEY.txt. The main configuration keeps only a reference, and the value is never shown here.")).toBeInTheDocument();
  expect(screen.getByText("Leave the field empty to keep the current credential. Enter a new value only when you want to replace it.")).toBeInTheDocument();
  expect(screen.getByLabelText("Region")).toHaveValue("CN");
  // Optional/advanced fields are not rendered until the disclosure opens, so
  // this is the real "collapsed" assertion: a required field such as Region
  // above must stay on the page either way.
  expect(screen.queryByLabelText("Retries")).not.toBeInTheDocument();

  // Advanced fields sit inside a disclosure so expanding them grows the panel
  // in place instead of pushing a standalone toggle button down the page.
  // jsdom does not implement <details> toggling on click, so drive `open`
  // directly and dispatch the same toggle event a real browser would.
  const advanced = screen.getByText("Advanced settings").closest("details");
  expect(advanced).not.toBeNull();
  advanced!.open = true;
  fireEvent(advanced!, new Event("toggle"));
  expect(screen.getByLabelText("Retries")).toHaveValue(3);
  expect(screen.getByLabelText("Mode")).toHaveValue("safe");
  // Required fields are not part of the disclosure.
  expect(
    screen.getByText("Advanced settings").closest("details")?.contains(screen.getByLabelText("Region")),
  ).toBe(false);
});

test("provider setup saves secret only in the request and tests through the backend", async () => {
  const { onConfigChanged } = renderPage();
  await screen.findByTestId("provider-setup-page");

  fireEvent.change(screen.getByLabelText("API key"), { target: { value: "entered-value" } });
  fireEvent.change(screen.getByLabelText("Region"), { target: { value: "US" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith({
    providerId: "kimi-work",
    displayName: "Kimi work",
    values: { REGION: "US", RETRIES: 3, MODE: "safe" },
    secretUpdates: { API_KEY: "entered-value" },
  }));
  await waitFor(() => expect(apiMocks.testProviderSetup).toHaveBeenCalledWith("kimi-work"));
  expect(onConfigChanged).toHaveBeenCalledTimes(2);
  expect(onConfigChanged).toHaveBeenLastCalledWith({
    success: true,
    provider: { windows: [{ id: "daily" }] },
  });
  expect(await screen.findByText("Configuration works. This Provider is now enabled.")).toBeInTheDocument();
  expect(screen.getByLabelText("API key")).toHaveValue("");
});

test("provider setup keeps the page open after a failed test", async () => {
  renderPage();
  apiMocks.testProviderSetup.mockResolvedValueOnce({ success: false, provider: null });
  await screen.findByTestId("provider-setup-page");

  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  expect(await screen.findByText("Your configuration was saved safely but is still disabled. Update it and try again.")).toBeInTheDocument();
  expect(screen.getByTestId("provider-setup-page")).toBeInTheDocument();
});

test("provider setup does not replay an earlier close request on mount", async () => {
  const onRequestClose = vi.fn();
  renderPage(descriptor, { closeRequest: 1, onRequestClose });

  expect(await screen.findByTestId("provider-setup-page")).toBeInTheDocument();
  await waitFor(() => expect(apiMocks.getProviderSetup).toHaveBeenCalledWith("kimi-work"));
  expect(onRequestClose).not.toHaveBeenCalled();
});

test("providers with only optional fields still save and test through the shared flow", async () => {
  renderPage({
    ...descriptor,
    providerId: "acme-local",
    providerType: "acme-usage",
    canAutoDetect: true,
    fields: [
      {
        name: "ACME_ACCOUNT_ID",
        label: "Acme account id",
        kind: "string",
        required: false,
        configured: false,
        source: "default",
      },
    ],
  });
  await screen.findByTestId("provider-setup-page");

  expect(screen.queryByText("This Provider first tries to use its local sign-in information. You can test it without filling the optional fields.")).not.toBeInTheDocument();
  expect(screen.queryByTestId("provider-setup-credential-sources")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith({
    providerId: "acme-local",
    displayName: "Kimi work",
    values: { ACME_ACCOUNT_ID: null },
    secretUpdates: {},
  }));
  await waitFor(() => expect(apiMocks.testProviderSetup).toHaveBeenCalledWith("acme-local"));
});

test("provider setup can view and copy a managed credential without saving it", async () => {
  apiMocks.revealManagedSecret.mockResolvedValue({ value: "sk-managed-secret" });
  apiMocks.copyManagedSecret.mockResolvedValue(undefined);

  renderPage();

  const revealButton = await screen.findByTestId("reveal-secret-API_KEY");
  vi.useFakeTimers();
  try {
    await act(async () => {
      fireEvent.click(revealButton);
    });
    expect(screen.getByTestId("revealed-secret-API_KEY")).toHaveTextContent(
      "sk-managed-secret"
    );
    expect(apiMocks.revealManagedSecret).toHaveBeenCalledWith("kimi-work", "API_KEY");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(16000);
    });
    expect(screen.getByTestId("revealed-secret-API_KEY")).toHaveTextContent(
      "sk-managed-secret"
    );
  } finally {
    vi.useRealTimers();
  }

  fireEvent.click(screen.getByTestId("copy-secret-API_KEY"));
  await waitFor(() =>
    expect(apiMocks.copyManagedSecret).toHaveBeenCalledWith("kimi-work", "API_KEY")
  );
  expect(
    await screen.findByText("Copied.")
  ).toBeInTheDocument();
  expect(screen.getByTestId("revealed-secret-API_KEY")).toHaveTextContent("sk-managed-secret");

  fireEvent.click(screen.getByRole("button", { name: "Hide" }));
  expect(screen.queryByTestId("revealed-secret-API_KEY")).not.toBeInTheDocument();
  expect(screen.getByTestId("copy-secret-API_KEY")).toBeEnabled();
});

test("provider setup collapses optional credentials and lists undeclared variables", async () => {
  const grouped: ProviderSetupDescriptor = {
    ...descriptor,
    unknownEnvVars: ["LEGACY_FLAG"],
    fields: [
      ...descriptor.fields,
      {
        name: "OPTIONAL_TEAM",
        label: "Team",
        kind: "secret",
        required: false,
        configured: false,
        source: "missing",
      },
    ],
  };

  renderPage(grouped);

  expect(await screen.findByText("Optional credentials (1)")).toBeInTheDocument();
  expect(screen.getByTestId("provider-setup-unknown-vars")).toHaveTextContent("LEGACY_FLAG");
});

test("providers with no fields can save and test", async () => {
  renderPage({ ...descriptor, fields: [], canAutoDetect: true });
  fireEvent.click(await screen.findByRole("button", { name: "Save and test" }));
  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith({
    providerId: "kimi-work",
    displayName: "Kimi work",
    values: {},
    secretUpdates: {},
  }));
  await waitFor(() => expect(apiMocks.testProviderSetup).toHaveBeenCalledWith("kimi-work"));
});

test("multiple credentials keep blank replacements and send only explicit changes", async () => {
  const field = descriptor.fields[0];
  renderPage({
    ...descriptor,
    fields: [field, { ...field, name: "SECOND_KEY", label: "Second key", required: false }],
  });
  const first = await screen.findByLabelText("API key");
  const second = screen.getByLabelText("Second key");
  fireEvent.change(first, { target: { value: "temporary" } });
  fireEvent.change(first, { target: { value: "" } });
  fireEvent.change(second, { target: { value: "temporary" } });
  fireEvent.change(second, { target: { value: "   " } });
  fireEvent.click(screen.getByRole("button", { name: "Save without testing" }));
  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith({
    providerId: "kimi-work", displayName: "Kimi work", values: {}, secretUpdates: {},
  }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Save without testing" })).toBeEnabled());

  apiMocks.revealManagedSecret.mockResolvedValueOnce({ value: "first-key" }).mockResolvedValueOnce({ value: "second-key" });
  fireEvent.click(screen.getByTestId("reveal-secret-API_KEY"));
  expect(await screen.findByTestId("revealed-secret-API_KEY")).toHaveTextContent("first-key");
  fireEvent.click(screen.getByTestId("reveal-secret-SECOND_KEY"));
  expect(await screen.findByTestId("revealed-secret-SECOND_KEY")).toHaveTextContent("second-key");
  expect(screen.getByTestId("revealed-secret-API_KEY")).toHaveTextContent("first-key");
  fireEvent.click(screen.getByTestId("copy-secret-SECOND_KEY"));
  await waitFor(() => expect(apiMocks.copyManagedSecret).toHaveBeenCalledWith("kimi-work", "SECOND_KEY"));
  await waitFor(() => expect(screen.getByRole("button", { name: "Save without testing" })).toBeEnabled());

  fireEvent.change(screen.getByLabelText("API key"), { target: { value: "replacement" } });
  fireEvent.click(screen.getAllByRole("button", { name: "Clear" })[1]);
  fireEvent.click(screen.getByRole("button", { name: "Save without testing" }));
  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenLastCalledWith({
    providerId: "kimi-work", displayName: "Kimi work", values: {},
    secretUpdates: { API_KEY: "replacement", SECOND_KEY: null },
  }));
});

test("provider setup can move a plaintext credential to the managed store", async () => {
  const literalDescriptor: ProviderSetupDescriptor = {
    ...descriptor,
    fields: descriptor.fields.map((field) =>
      field.name === "API_KEY" ? { ...field, source: "literal" } : field
    ),
  };
  const managedDescriptor: ProviderSetupDescriptor = {
    ...literalDescriptor,
    fields: literalDescriptor.fields.map((field) =>
      field.name === "API_KEY" ? { ...field, source: "managedLocalFile" } : field
    ),
  };
  apiMocks.adoptParameterAsManagedSecret.mockResolvedValue({
    descriptor: managedDescriptor,
    adopted: true,
  });

  const { onConfigChanged } = renderPage(literalDescriptor);
  const adopt = await screen.findByTestId("adopt-secret-API_KEY");

  fireEvent.click(adopt);

  await waitFor(() =>
    expect(apiMocks.adoptParameterAsManagedSecret).toHaveBeenCalledWith(
      "kimi-work",
      "API_KEY"
    )
  );
  await waitFor(() => expect(onConfigChanged).toHaveBeenCalled());
  await waitFor(() => expect(screen.queryByTestId("adopt-secret-API_KEY")).toBeNull());
});

const acmeFields: ProviderSetupField[] = [
  {
    name: "ACME_CREDENTIAL_SOURCE",
    label: "Credential source",
    kind: "select",
    required: false,
    options: ["signin", "local-file", "manual"],
    configured: false,
    source: "missing",
  },
  {
    name: "ACME_ACCESS_TOKEN",
    label: "Acme access token",
    kind: "secret",
    required: false,
    configured: false,
    source: "missing",
  },
  {
    name: "ACME_ACCOUNT_ID",
    label: "Acme account id",
    kind: "string",
    required: false,
    configured: false,
    source: "missing",
  },
  {
    name: "ACME_AUTH_FILE",
    label: "Acme auth file",
    kind: "string",
    required: false,
    configured: false,
    source: "missing",
  },
  {
    name: "QBWIN_PROXY_URL",
    label: "Provider proxy URL",
    kind: "string",
    required: false,
    configured: false,
    source: "missing",
    advanced: true,
  },
];

const sessionState = (connected: boolean, needsReauth = false): ProviderAuthMethodState => ({
  kind: "session",
  connected,
  needsReauth,
});

const fileState = (detected: boolean, expired = false): ProviderAuthMethodState => ({
  kind: "file",
  detected,
  expired,
  path: "~/.acme/auth.json",
});

/** The auth block of a fake Provider: a device sign-in, a local file, and
 *  fields filled in by hand, in manifest order. */
const acmeMethods: ProviderAuthMethod[] = [
  {
    id: "signin",
    kind: "session",
    label: "Acme sign-in",
    description: "Sign in to the Acme account to monitor. No local Acme is needed.",
    hint: "If prompted, enable device code authorization in Acme Settings → Security.",
    fields: [],
    requiredFields: [],
    state: sessionState(false),
  },
  {
    id: "local-file",
    kind: "file",
    label: "Local Acme credentials",
    expiredHint: "Its access token has expired. Acme Desktop or the CLI renews it only while running.",
    fields: [],
    requiredFields: [],
    state: fileState(true),
  },
  {
    id: "manual",
    kind: "fields",
    label: "Enter manually",
    description: "Provide an access token or an auth file yourself.",
    fields: ["ACME_ACCESS_TOKEN", "ACME_ACCOUNT_ID", "ACME_AUTH_FILE"],
    requiredFields: ["ACME_ACCESS_TOKEN", "ACME_AUTH_FILE"],
    state: { kind: "fields", configured: false },
  },
];

function acmeDescriptor(
  auth: Partial<ProviderAuthSetup> = {},
  fields: ProviderSetupField[] = acmeFields,
): ProviderSetupDescriptor {
  return {
    providerId: "acme-work",
    providerType: "acme-usage",
    displayName: "Acme work",
    setupState: "pending",
    hasUnknownEnvVars: false,
    canAutoDetect: true,
    fields,
    auth: {
      methodField: "ACME_CREDENTIAL_SOURCE",
      methods: acmeMethods,
      ...auth,
    },
  };
}

/** The same descriptor with one auth method replaced. */
function withMethod(
  setup: ProviderSetupDescriptor,
  id: string,
  patch: Partial<ProviderAuthMethod>,
): ProviderSetupDescriptor {
  return {
    ...setup,
    auth: {
      ...setup.auth!,
      methods: setup.auth!.methods.map((method) => (method.id === id ? { ...method, ...patch } : method)),
    },
  };
}

const withSession = (setup: ProviderSetupDescriptor, connected: boolean, needsReauth = false) =>
  withMethod(setup, "signin", { state: sessionState(connected, needsReauth) });

const deviceAttempt = {
  attemptId: "test-attempt",
  userCode: "TEST-CODE",
  verificationUrl: "https://example.com/device",
  intervalMs: 5000,
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((onResolve) => { resolve = onResolve; });
  return { promise, resolve };
}

/** Opens the sign-in method, which holds the sign-in controls. */
async function openAcmeSignIn(): Promise<HTMLElement> {
  await screen.findByTestId("provider-setup-page");
  fireEvent.click(screen.getByRole("radio", { name: "Acme sign-in" }));
  return screen.findByRole("button", { name: "Sign in" });
}

test("detected local credentials are selected by default and the sign-in stays one choice away", async () => {
  renderPage(acmeDescriptor());
  await screen.findByTestId("provider-setup-page");

  expect(screen.getByText("Credential source", { selector: "legend" })).toBeInTheDocument();
  // One card per method, in manifest order.
  expect(screen.getAllByRole("radio").map((radio) => radio.getAttribute("value"))).toEqual([
    "signin",
    "local-file",
    "manual",
  ]);
  expect(screen.getByRole("radio", { name: "Local Acme credentials" })).toBeChecked();
  expect(screen.getByText("Detected and in use: ~/.acme/auth.json")).toBeInTheDocument();
  // The other methods stay closed until they are chosen.
  expect(screen.queryByRole("button", { name: "Sign in" })).not.toBeInTheDocument();
  expect(screen.queryByLabelText("Acme access token")).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("radio", { name: "Acme sign-in" }));
  expect(await screen.findByRole("button", { name: "Sign in" })).toBeEnabled();
  expect(screen.getByRole("radio", { name: "Local Acme credentials" })).not.toBeChecked();
  expect(screen.getByText("Detected: ~/.acme/auth.json")).toBeInTheDocument();
  expect(apiMocks.getProviderSetup).toHaveBeenCalledTimes(1);
});

test("a derived choice is not written into the setup until the user picks it", async () => {
  renderPage(acmeDescriptor());
  await screen.findByTestId("provider-setup-page");
  expect(screen.getByRole("radio", { name: "Local Acme credentials" })).toBeChecked();

  fireEvent.click(screen.getByRole("button", { name: "Save without testing" }));

  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith(expect.objectContaining({
    values: expect.objectContaining({ ACME_CREDENTIAL_SOURCE: null }),
  })));
});

test("without any usable credentials the sign-in is the suggested method", async () => {
  renderPage(withMethod(acmeDescriptor(), "local-file", { state: fileState(false) }));
  await screen.findByTestId("provider-setup-page");

  expect(screen.getByRole("radio", { name: "Acme sign-in" })).toBeChecked();
  expect(screen.getByText("Sign in to the Acme account to monitor. No local Acme is needed.")).toBeInTheDocument();
  expect(screen.getByText("Not found: ~/.acme/auth.json")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
});

test("a missing local file shows the manifest's explanation when it has one", async () => {
  renderPage(withMethod(acmeDescriptor(), "local-file", {
    description: "Created by signing in to Acme Desktop.",
    state: fileState(false),
  }));
  await screen.findByTestId("provider-setup-page");

  expect(screen.getByText("Created by signing in to Acme Desktop.")).toBeInTheDocument();
  expect(screen.queryByText(/Not found/)).not.toBeInTheDocument();
});

test("an expired local access token is pointed out where the local method is chosen", async () => {
  renderPage(withMethod(acmeDescriptor(), "local-file", { state: fileState(true, true) }));
  await screen.findByTestId("provider-setup-page");

  expect(screen.getByRole("radio", { name: "Local Acme credentials" })).toBeChecked();
  expect(screen.getByText(/Its access token has expired/)).toBeInTheDocument();
});

test("a stored sign-in is the method in use and keeps the local one in view", async () => {
  renderPage(withSession(acmeDescriptor(), true));
  await screen.findByTestId("provider-setup-page");

  expect(screen.getByRole("radio", { name: "Acme sign-in" })).toBeChecked();
  expect(screen.getByText("Connected")).toBeInTheDocument();
  expect(screen.getByText("Detected: ~/.acme/auth.json")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Sign in again" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Disconnect" })).toBeEnabled();

  // Choosing another method explicitly leaves the stored sign-in connected.
  fireEvent.click(screen.getByRole("radio", { name: "Local Acme credentials" }));
  expect(screen.getByRole("radio", { name: "Acme sign-in" })).not.toBeChecked();
  expect(screen.getByText("Connected, not in use")).toBeInTheDocument();
  expect(screen.getByText("Detected and in use: ~/.acme/auth.json")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Disconnect" })).not.toBeInTheDocument();
});

test("the fields method owns its fields and its choice is saved with the setup", async () => {
  renderPage(acmeDescriptor());
  await screen.findByTestId("provider-setup-page");

  // None of the auth fields leak into the generic groups.
  expect(screen.queryByText(/^Optional credentials/)).not.toBeInTheDocument();
  const advanced = screen.getByText("Advanced settings").closest("details");
  expect(advanced).not.toBeNull();
  advanced!.open = true;
  fireEvent(advanced!, new Event("toggle"));
  expect(screen.getByLabelText("Provider proxy URL")).toBeInTheDocument();
  expect(screen.queryByLabelText("Acme access token")).not.toBeInTheDocument();
  expect(screen.queryByLabelText("Acme account id")).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("radio", { name: "Enter manually" }));
  fireEvent.change(screen.getByLabelText("Acme access token"), { target: { value: "manual-token" } });
  fireEvent.change(screen.getByLabelText("Acme account id"), { target: { value: "manual-account" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith(expect.objectContaining({
    providerId: "acme-work",
    values: expect.objectContaining({
      ACME_CREDENTIAL_SOURCE: "manual",
      ACME_ACCOUNT_ID: "manual-account",
    }),
    secretUpdates: { ACME_ACCESS_TOKEN: "manual-token" },
  })));
  await waitFor(() => expect(apiMocks.testProviderSetup).toHaveBeenCalledWith("acme-work"));
});

test("an explicit sign-in choice is not saved before the sign-in is completed", async () => {
  renderPage(acmeDescriptor());
  await screen.findByTestId("provider-setup-page");

  fireEvent.click(screen.getByRole("radio", { name: "Acme sign-in" }));
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  const status = await screen.findByTestId("provider-setup-status");
  expect(status).toHaveClass("provider-setup__status--error");
  expect(status).toHaveTextContent("Sign in first, or choose another credential source.");
  expect(apiMocks.saveProviderSetup).not.toHaveBeenCalled();

  // A problem reported for one method no longer applies once another is chosen.
  fireEvent.click(screen.getByRole("radio", { name: "Local Acme credentials" }));
  expect(screen.queryByTestId("provider-setup-status")).not.toBeInTheDocument();
});

test("a fields choice needs a required field, not the account id alone", async () => {
  renderPage(acmeDescriptor());
  await screen.findByTestId("provider-setup-page");

  fireEvent.click(screen.getByRole("radio", { name: "Enter manually" }));
  fireEvent.change(screen.getByLabelText("Acme account id"), { target: { value: "account-only" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));
  expect(await screen.findByTestId("provider-setup-status")).toHaveTextContent(
    "Enter at least one of: Acme access token, Acme auth file, or choose another credential source.",
  );
  expect(apiMocks.saveProviderSetup).not.toHaveBeenCalled();

  fireEvent.change(screen.getByLabelText("Acme auth file"), { target: { value: "D:\\acme\\auth.json" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));
  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith(expect.objectContaining({
    values: expect.objectContaining({
      ACME_CREDENTIAL_SOURCE: "manual",
      ACME_AUTH_FILE: "D:\\acme\\auth.json",
    }),
  })));
});

test("authorization polls sequentially and refreshes only the connection status", async () => {
  const firstPoll = deferred<boolean>();
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  apiMocks.pollProviderSignIn.mockReturnValueOnce(firstPoll.promise).mockResolvedValueOnce(true);
  const setup = acmeDescriptor();
  renderPage(setup);
  const connect = await openAcmeSignIn();
  apiMocks.getProviderSetup.mockResolvedValue(withSession(setup, true));

  fireEvent.change(screen.getByLabelText("Account name"), { target: { value: "Unsaved account" } });
  vi.useFakeTimers();
  try {
    await act(async () => fireEvent.click(connect));
    expect(apiMocks.startProviderSignIn).toHaveBeenCalledWith("acme-work");
    expect(screen.getByText("TEST-CODE")).toBeInTheDocument();
    expect(screen.getByText(/enable device code authorization in Acme Settings/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("link", { name: "Open verification page" }));
    expect(apiMocks.openExternalLink).toHaveBeenCalledWith(deviceAttempt.verificationUrl);

    await act(async () => vi.advanceTimersByTimeAsync(4999));
    expect(apiMocks.pollProviderSignIn).not.toHaveBeenCalled();
    await act(async () => vi.advanceTimersByTimeAsync(1));
    expect(apiMocks.pollProviderSignIn).toHaveBeenCalledWith("acme-work", "test-attempt");
    await act(async () => vi.advanceTimersByTimeAsync(15000));
    expect(apiMocks.pollProviderSignIn).toHaveBeenCalledTimes(1);
    await act(async () => firstPoll.resolve(false));
    await act(async () => vi.advanceTimersByTimeAsync(4999));
    expect(apiMocks.pollProviderSignIn).toHaveBeenCalledTimes(1);
    await act(async () => vi.advanceTimersByTimeAsync(1));

    expect(apiMocks.pollProviderSignIn).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "Sign in again" })).toBeInTheDocument();
    expect(screen.getByText("Connected")).toBeInTheDocument();
    expect(screen.queryByText("TEST-CODE")).not.toBeInTheDocument();
    expect(apiMocks.getProviderSetup).toHaveBeenCalledTimes(2);
    // Nothing about the unsaved form was touched by the status refresh.
    expect(screen.getByLabelText("Account name")).toHaveValue("Unsaved account");
    expect(screen.getByRole("radio", { name: "Acme sign-in" })).toBeChecked();
    expect(apiMocks.saveProviderSetup).not.toHaveBeenCalled();
    expect(apiMocks.testProviderSetup).not.toHaveBeenCalled();
  } finally {
    vi.useRealTimers();
  }
});

test("canceling an in-flight poll clears the code and prevents further polling", async () => {
  const pendingPoll = deferred<boolean>();
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  apiMocks.pollProviderSignIn.mockReturnValueOnce(pendingPoll.promise);
  renderPage(acmeDescriptor());
  const connect = await openAcmeSignIn();

  vi.useFakeTimers();
  try {
    await act(async () => fireEvent.click(connect));
    await act(async () => vi.advanceTimersByTimeAsync(deviceAttempt.intervalMs));
    fireEvent.click(screen.getByRole("button", { name: "Cancel sign-in" }));
    // Ending a sign-in asks first: it may already be completed in the browser.
    expect(screen.getByRole("dialog", { name: "Cancel this sign-in?" })).toBeInTheDocument();
    expect(screen.getByText("TEST-CODE")).toBeInTheDocument();
    expect(apiMocks.cancelProviderSignIn).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("confirm-provider-sign-in-action"));
    expect(screen.queryByText("TEST-CODE")).not.toBeInTheDocument();
    await act(async () => pendingPoll.resolve(false));
    expect(apiMocks.cancelProviderSignIn).toHaveBeenCalledWith("acme-work", "test-attempt");
    await act(async () => vi.advanceTimersByTimeAsync(deviceAttempt.intervalMs * 2));
    expect(apiMocks.pollProviderSignIn).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
  } finally {
    vi.useRealTimers();
  }
});

test("leaving Provider setup cancels an attempt whose device code arrives later", async () => {
  const pendingStart = deferred<typeof deviceAttempt>();
  apiMocks.startProviderSignIn.mockReturnValueOnce(pendingStart.promise);
  const { unmount } = renderPage(acmeDescriptor());
  fireEvent.click(await screen.findByRole("radio", { name: "Acme sign-in" }));
  fireEvent.click(await screen.findByRole("button", { name: "Sign in" }));
  unmount();
  await act(async () => pendingStart.resolve(deviceAttempt));

  expect(apiMocks.cancelProviderSignIn).toHaveBeenCalledWith("acme-work", "test-attempt");
  expect(apiMocks.pollProviderSignIn).not.toHaveBeenCalled();
});

test("switching the method away from the sign-in cancels a pending authorization", async () => {
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  renderPage(acmeDescriptor());
  const connect = await openAcmeSignIn();

  vi.useFakeTimers();
  try {
    await act(async () => fireEvent.click(connect));
    expect(screen.getByText("TEST-CODE")).toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }

  fireEvent.click(screen.getByRole("radio", { name: "Local Acme credentials" }));
  // The sign-in controls unmount with the card; their cleanup cancels the attempt.
  await waitFor(() => expect(apiMocks.cancelProviderSignIn).toHaveBeenCalledWith("acme-work", "test-attempt"));
  expect(screen.queryByText("TEST-CODE")).not.toBeInTheDocument();
  expect(apiMocks.pollProviderSignIn).not.toHaveBeenCalled();
});

test("disconnecting falls back to the detected local credentials and keeps unsaved edits", async () => {
  renderPage(withSession(acmeDescriptor(), true));
  const disconnect = await screen.findByRole("button", { name: "Disconnect" });
  fireEvent.change(screen.getByLabelText("Account name"), { target: { value: "Unsaved account" } });
  apiMocks.getProviderSetup.mockResolvedValue(acmeDescriptor());
  fireEvent.click(disconnect);
  // Dropping a stored sign-in asks first.
  expect(screen.getByRole("dialog", { name: "Disconnect this account?" })).toBeInTheDocument();
  expect(apiMocks.disconnectProviderSignIn).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId("confirm-provider-sign-in-action"));

  expect(await screen.findByRole("radio", { name: "Local Acme credentials" })).toBeChecked();
  expect(screen.getByText("Detected and in use: ~/.acme/auth.json")).toBeInTheDocument();
  expect(apiMocks.disconnectProviderSignIn).toHaveBeenCalledWith("acme-work");
  expect(apiMocks.getProviderSetup).toHaveBeenCalledTimes(2);
  expect(screen.getByLabelText("Account name")).toHaveValue("Unsaved account");
  expect(apiMocks.saveProviderSetup).not.toHaveBeenCalled();
  expect(apiMocks.testProviderSetup).not.toHaveBeenCalled();
});

test("an expired connection offers sign-in again and disconnect", async () => {
  const setup = acmeDescriptor();
  renderPage(withSession(setup, true));
  await screen.findByRole("button", { name: "Sign in again" });
  apiMocks.testProviderSetup.mockResolvedValueOnce({ success: false, errorCategory: "authentication" });
  apiMocks.getProviderSetup.mockResolvedValue(withSession(setup, false, true));
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  expect(await screen.findByRole("button", { name: "Sign in again" })).toBeEnabled();
  expect(screen.getByText("Sign-in required")).toBeInTheDocument();
  apiMocks.getProviderSetup.mockResolvedValue(acmeDescriptor());
  fireEvent.click(screen.getByRole("button", { name: "Disconnect" }));
  fireEvent.click(screen.getByTestId("confirm-provider-sign-in-action"));
  expect(await screen.findByRole("radio", { name: "Local Acme credentials" })).toBeChecked();
  expect(apiMocks.disconnectProviderSignIn).toHaveBeenCalledWith("acme-work");
});

test("the device code can be copied and the waiting line says that authorization is polled", async () => {
  const writeText = vi.fn(async () => undefined);
  Object.defineProperty(window.navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
  const firstPoll = deferred<boolean>();
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  apiMocks.pollProviderSignIn.mockReturnValueOnce(firstPoll.promise).mockResolvedValueOnce(true);
  renderPage(acmeDescriptor());
  const connect = await openAcmeSignIn();
  apiMocks.getProviderSetup.mockResolvedValue(acmeDescriptor());

  vi.useFakeTimers();
  try {
    await act(async () => fireEvent.click(connect));
    const panel = screen.getByTestId("provider-setup-source-signin");
    expect(within(panel).getByRole("status")).toHaveTextContent("Checked automatically every 5 s.");

    fireEvent.click(screen.getByTestId("provider-sign-in-copy-code"));
    await act(async () => Promise.resolve());
    expect(writeText).toHaveBeenCalledWith("TEST-CODE");
    expect(screen.getByTestId("provider-sign-in-copy-code")).toHaveTextContent("Copied");

    // While a poll request is in flight the line says so; between polls it
    // goes back to the waiting text.
    await act(async () => vi.advanceTimersByTimeAsync(deviceAttempt.intervalMs));
    expect(within(panel).getByRole("status")).toHaveTextContent("Checking whether you have signed in…");
    await act(async () => firstPoll.resolve(false));
    expect(within(panel).getByRole("status")).toHaveTextContent("Checked automatically every 5 s.");

    // The copy feedback does not outlive the code.
    await act(async () => vi.advanceTimersByTimeAsync(deviceAttempt.intervalMs + 1));
    await act(async () => vi.advanceTimersByTimeAsync(0));
    expect(screen.queryByText("TEST-CODE")).not.toBeInTheDocument();
  } finally {
    vi.useRealTimers();
    Object.defineProperty(window.navigator, "clipboard", { configurable: true, value: undefined });
  }
});

test("a copy failure is reported instead of failing silently", async () => {
  Object.defineProperty(window.navigator, "clipboard", {
    configurable: true,
    value: { writeText: vi.fn(async () => { throw new Error("clipboard busy"); }) },
  });
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  const { unmount } = renderPage(acmeDescriptor());
  const connect = await openAcmeSignIn();

  vi.useFakeTimers();
  try {
    await act(async () => fireEvent.click(connect));
    fireEvent.click(screen.getByTestId("provider-sign-in-copy-code"));
    await act(async () => Promise.resolve());
    await act(async () => Promise.resolve());
    expect(screen.getByRole("alert")).toHaveTextContent("Could not copy the device code");
    expect(screen.getByTestId("provider-sign-in-copy-code")).toHaveTextContent("Copy device code");
    // The attempt is still pending. Unmount here, inside the test, so the
    // cancel its cleanup issues is accounted for now and not by the next test.
    await act(async () => unmount());
    expect(apiMocks.cancelProviderSignIn).toHaveBeenCalledWith("acme-work", "test-attempt");
  } finally {
    vi.useRealTimers();
    Object.defineProperty(window.navigator, "clipboard", { configurable: true, value: undefined });
  }
});

test("dismissing the confirmation leaves the sign-in untouched", async () => {
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  // The poll after the dismissed dialog reports "not yet", the one after
  // that completes the sign-in.
  apiMocks.pollProviderSignIn.mockReturnValueOnce(false).mockReturnValueOnce(true);
  apiMocks.getProviderSetup.mockResolvedValue(withSession(acmeDescriptor(), true));
  renderPage(withSession(acmeDescriptor(), true));
  await screen.findByRole("button", { name: "Disconnect" });

  vi.useFakeTimers();
  try {
    fireEvent.click(screen.getByRole("button", { name: "Sign in again" }));
    await act(async () => Promise.resolve());
    expect(screen.getByText("TEST-CODE")).toBeInTheDocument();

    // Cancel, then think better of it: polling simply goes on.
    fireEvent.click(screen.getByTestId("provider-sign-in-cancel"));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByText("TEST-CODE")).toBeInTheDocument();
    expect(apiMocks.cancelProviderSignIn).not.toHaveBeenCalled();
    await act(async () => vi.advanceTimersByTimeAsync(deviceAttempt.intervalMs));
    expect(apiMocks.pollProviderSignIn).toHaveBeenCalledTimes(1);
    await act(async () => vi.advanceTimersByTimeAsync(deviceAttempt.intervalMs));
    expect(screen.queryByText("TEST-CODE")).not.toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }

  // Back in the idle state, a stored session survives a dismissed
  // disconnect as well.
  const disconnect = await screen.findByRole("button", { name: "Disconnect" });
  await waitFor(() => expect(disconnect).toBeEnabled());
  fireEvent.click(disconnect);
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(apiMocks.disconnectProviderSignIn).not.toHaveBeenCalled();
  expect(screen.getByText("Connected")).toBeInTheDocument();
});

test("a failed poll clears the code and lets the user retry", async () => {
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  apiMocks.pollProviderSignIn.mockRejectedValueOnce("poll failed");
  renderPage(acmeDescriptor());
  const connect = await openAcmeSignIn();

  vi.useFakeTimers();
  try {
    await act(async () => fireEvent.click(connect));
    await act(async () => vi.advanceTimersByTimeAsync(deviceAttempt.intervalMs));
    expect(screen.getByRole("alert")).toHaveTextContent("Sign-in failed");
    expect(screen.queryByText("TEST-CODE")).not.toBeInTheDocument();
    // The manifest hint stays next to the failure so the user knows what to allow.
    expect(screen.getByText(/enable device code authorization in Acme Settings/)).toBeInTheDocument();
    expect(apiMocks.cancelProviderSignIn).toHaveBeenCalledWith("acme-work", "test-attempt");
    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
  } finally {
    vi.useRealTimers();
  }
});

test("method text follows the app language and falls back to the manifest text", async () => {
  const localized = withMethod(
    withMethod(
      withMethod(acmeDescriptor(), "local-file", { state: fileState(false) }),
      "signin",
      {
        localized: {
          "zh-CN": {
            label: "Acme 登录",
            description: "独立登录要监控的 Acme 账号。",
            hint: "如有提示，请在 Acme 的「设置 → 安全」中启用设备代码授权。",
          },
        },
      },
    ),
    "manual",
    { localized: { "zh-CN": { description: "自行填写。" } } },
  );

  const chinese = renderPage(localized, {}, "zh-CN");
  await screen.findByTestId("provider-setup-page");
  expect(screen.getByText("凭据来源", { selector: "legend" })).toBeInTheDocument();
  expect(screen.getByRole("radio", { name: "Acme 登录" })).toBeChecked();
  expect(screen.getByText("独立登录要监控的 Acme 账号。")).toBeInTheDocument();
  expect(screen.getByText("未检测到：~/.acme/auth.json")).toBeInTheDocument();
  // A text the override leaves out keeps the manifest's plain text.
  expect(screen.getByRole("radio", { name: "Enter manually" })).toBeInTheDocument();
  expect(screen.getByText("自行填写。")).toBeInTheDocument();
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  fireEvent.click(screen.getByRole("button", { name: "登录" }));
  expect(await screen.findByText("TEST-CODE")).toBeInTheDocument();
  expect(screen.getByText("如有提示，请在 Acme 的「设置 → 安全」中启用设备代码授权。")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "打开验证页面" })).toBeInTheDocument();
  chinese.unmount();

  // A language the manifest does not override reads the plain text throughout.
  const english = renderPage(localized, {}, "en");
  await screen.findByTestId("provider-setup-page");
  expect(screen.getByText("Credential source", { selector: "legend" })).toBeInTheDocument();
  expect(screen.getByRole("radio", { name: "Acme sign-in" })).toBeChecked();
  expect(screen.getByText("Sign in to the Acme account to monitor. No local Acme is needed.")).toBeInTheDocument();
  expect(screen.getByText("Provide an access token or an auth file yourself.")).toBeInTheDocument();
  apiMocks.startProviderSignIn.mockResolvedValueOnce(deviceAttempt);
  fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
  expect(await screen.findByText("TEST-CODE")).toBeInTheDocument();
  expect(screen.getByText(/enable device code authorization in Acme Settings/)).toBeInTheDocument();
  english.unmount();
});

test("a Provider without an auth block keeps every field in the generic groups", async () => {
  renderPage({ ...acmeDescriptor(), auth: undefined });
  await screen.findByTestId("provider-setup-page");

  expect(screen.queryByTestId("provider-setup-credential-sources")).not.toBeInTheDocument();
  expect(screen.queryByRole("radio")).not.toBeInTheDocument();
  // The secret lands in the optional credentials group.
  expect(screen.getByText("Optional credentials (1)")).toBeInTheDocument();
  expect(screen.getByLabelText("Acme access token")).toBeInTheDocument();
  // The method select and the text fields are optional, hence advanced.
  const advanced = screen.getByText("Advanced settings").closest("details");
  expect(advanced).not.toBeNull();
  advanced!.open = true;
  fireEvent(advanced!, new Event("toggle"));
  expect(screen.getByLabelText("Credential source")).toHaveValue("");
  expect(screen.getByLabelText("Acme account id")).toBeInTheDocument();
  expect(screen.getByLabelText("Acme auth file")).toBeInTheDocument();
});

test("an auth block without methods is ignored and leaves every field in place", async () => {
  renderPage(acmeDescriptor({ methods: [] }));
  await screen.findByTestId("provider-setup-page");

  expect(screen.queryByTestId("provider-setup-credential-sources")).not.toBeInTheDocument();
  expect(screen.queryByRole("radio")).not.toBeInTheDocument();
  expect(screen.getByText("Optional credentials (1)")).toBeInTheDocument();
  const advanced = screen.getByText("Advanced settings").closest("details");
  expect(advanced).not.toBeNull();
  advanced!.open = true;
  fireEvent(advanced!, new Event("toggle"));
  expect(screen.getByLabelText("Credential source")).toHaveValue("");
  expect(screen.getByLabelText("Acme account id")).toBeInTheDocument();
});

test("the auth block is not offered while the manifest does not declare its method field", async () => {
  renderPage(
    acmeDescriptor(
      { methodField: "ACME_METHOD" },
      acmeFields.filter((field) => field.name !== "ACME_CREDENTIAL_SOURCE"),
    ),
  );
  await screen.findByTestId("provider-setup-page");

  // Nothing is partitioned: every declared field stays in the generic groups.
  expect(screen.queryByTestId("provider-setup-credential-sources")).not.toBeInTheDocument();
  expect(screen.queryByRole("radio")).not.toBeInTheDocument();
  expect(screen.getByText("Optional credentials (1)")).toBeInTheDocument();
  const advanced = screen.getByText("Advanced settings").closest("details");
  expect(advanced).not.toBeNull();
  advanced!.open = true;
  fireEvent(advanced!, new Event("toggle"));
  expect(screen.getByLabelText("Acme account id")).toBeInTheDocument();
  expect(screen.getByLabelText("Acme auth file")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Save without testing" }));
  await waitFor(() => expect(apiMocks.saveProviderSetup).toHaveBeenCalledWith(expect.objectContaining({
    values: { ACME_ACCOUNT_ID: null, ACME_AUTH_FILE: null, QBWIN_PROXY_URL: null },
  })));
});

test("the test outcome is reported in one status block between the form and the actions", async () => {
  renderPage();
  await screen.findByTestId("provider-setup-page");
  expect(screen.queryByTestId("provider-setup-status")).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  const status = await screen.findByTestId("provider-setup-status");
  expect(status).toHaveClass("provider-setup__status--success");
  expect(status).toHaveTextContent("Connected successfully · 1 quota window(s)");
  expect(status).toHaveTextContent("Configuration works. This Provider is now enabled.");
  const form = document.querySelector(".provider-setup__form")!;
  const actions = document.querySelector(".settings-actions.provider-setup__actions")!;
  expect(form.compareDocumentPosition(status) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(status.compareDocumentPosition(actions) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

test("a failed test explains itself in the same status block", async () => {
  renderPage();
  apiMocks.testProviderSetup.mockResolvedValueOnce({ success: false, provider: null, errorCategory: "authentication" });
  await screen.findByTestId("provider-setup-page");

  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  const status = await screen.findByTestId("provider-setup-status");
  expect(status).toHaveClass("provider-setup__status--error");
  expect(status).toHaveTextContent("Your configuration was saved safely but is still disabled. Update it and try again.");
  expect(status.querySelector(".provider-setup__status-detail")).not.toBeNull();
});

test("a validation problem is reported in the status block as an error", async () => {
  renderPage();
  await screen.findByTestId("provider-setup-page");

  fireEvent.change(screen.getByLabelText("Region"), { target: { value: "" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and test" }));

  const status = await screen.findByTestId("provider-setup-status");
  expect(status).toHaveClass("provider-setup__status--error");
  expect(status).toHaveTextContent("Region");
  expect(apiMocks.saveProviderSetup).not.toHaveBeenCalled();
});
