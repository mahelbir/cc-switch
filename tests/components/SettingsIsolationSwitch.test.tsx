import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SettingsIsolationSwitch } from "@/components/settings/SettingsIsolationSwitch";
import type { AppId } from "@/lib/api";

const { invoke, toastError } = vi.hoisted(() => ({
  invoke: vi.fn(),
  toastError: vi.fn(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@/lib/toast", () => ({ toast: { error: toastError } }));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "tr" } }),
}));

let enabledApps: AppId[];
let refusal: Error | undefined;

function renderSwitches(...apps: AppId[]) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={queryClient}>
      {apps.map((app) => (
        <div key={app} data-testid={app}>
          <SettingsIsolationSwitch app={app} />
        </div>
      ))}
    </QueryClientProvider>,
  );
}

const switchOf = (app: AppId) =>
  within(screen.getByTestId(app)).getByRole("switch");

describe("SettingsIsolationSwitch", () => {
  beforeEach(() => {
    enabledApps = [];
    refusal = undefined;
    toastError.mockReset();
    invoke.mockReset();
    invoke.mockImplementation(
      async (
        command: string,
        args?: { app: AppId; enabled: boolean },
      ): Promise<AppId[] | void> => {
        if (command === "get_settings_isolation_apps") return enabledApps;
        if (refusal) throw refusal;
        enabledApps = args!.enabled ? [...enabledApps, args!.app] : [];
      },
    );
  });

  it("starts off for every app and turns on only the chosen one", async () => {
    renderSwitches("claude", "codex");
    await waitFor(() => expect(switchOf("claude")).toBeEnabled());
    expect(switchOf("claude")).not.toBeChecked();
    expect(switchOf("codex")).not.toBeChecked();

    fireEvent.click(switchOf("claude"));
    await waitFor(() => expect(switchOf("claude")).toBeChecked());
    expect(switchOf("codex")).not.toBeChecked();
    expect(invoke).toHaveBeenCalledWith("set_settings_isolation_enabled", {
      app: "claude",
      enabled: true,
    });
  });

  it("stays off and shows the reason when the change is refused", async () => {
    refusal = new Error("Direct mode only");
    renderSwitches("claude");
    await waitFor(() => expect(switchOf("claude")).toBeEnabled());
    fireEvent.click(switchOf("claude"));
    await waitFor(() =>
      expect(toastError).toHaveBeenCalledWith(expect.any(String), {
        description: "Direct mode only",
      }),
    );
    expect(switchOf("claude")).not.toBeChecked();
  });

  it("is absent for apps that keep every provider in one file", () => {
    renderSwitches("opencode");
    expect(screen.queryByRole("switch")).toBeNull();
    expect(invoke).not.toHaveBeenCalled();
  });
});
