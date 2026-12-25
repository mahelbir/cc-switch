import type { ReactNode } from "react";
import { QueryClientProvider } from "@tanstack/react-query";
import { render, renderHook, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { CommonConfigEditor } from "@/components/providers/forms/CommonConfigEditor";
import {
  settingsIsolationAppsKey,
  useIsolatedTranslation,
} from "@/hooks/useSettingsIsolation";
import type { AppId } from "@/lib/api";
import { createTestQueryClient } from "../utils/testQueryClient";

vi.mock("@/components/JsonEditor", () => ({ default: () => null }));

const THIS_PROVIDER_ONLY = /this provider only/;

const HINTS: Array<[AppId, string]> = [
  ["claude", "claudeConfig.keyFieldsHint"],
  ["claude", "claudeConfig.inactiveFieldsHint"],
  ["claude", "claudeConfig.hideAttributionHelp"],
  ["claude", "claudeConfig.effortMaxHelp"],
  ["codex", "codexConfig.keyFieldsHint"],
  ["gemini", "geminiConfig.keyFieldsHint"],
  ["gemini", "geminiConfig.inactiveFieldsHint"],
  ["grokbuild", "grokBuild.keyFieldsHint"],
  ["agy", "provider.form.agy.keyFieldsHint"],
];

function isolationWrapper(...enabledApps: AppId[]) {
  const queryClient = createTestQueryClient();
  queryClient.setQueryData(settingsIsolationAppsKey, enabledApps);
  return ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  );
}

describe("useIsolatedTranslation", () => {
  it.each(HINTS)("%s: %s follows the option", (app, hintKey) => {
    const isolated = renderHook(() => useIsolatedTranslation(app), {
      wrapper: isolationWrapper(app),
    });
    expect(isolated.result.current.t(hintKey)).toMatch(THIS_PROVIDER_ONLY);

    const otherApp: AppId = app === "claude" ? "codex" : "claude";
    const shared = renderHook(() => useIsolatedTranslation(app), {
      wrapper: isolationWrapper(otherApp),
    });
    expect(shared.result.current.t(hintKey)).toBe(hintKey);
  });

  it("leaves every other text and its default alone", () => {
    const { result } = renderHook(() => useIsolatedTranslation("claude"), {
      wrapper: isolationWrapper("claude"),
    });
    expect(
      result.current.t("claudeConfig.other", { defaultValue: "a {{x}}", x: 1 }),
    ).toBe("a 1");
  });

  it("reaches the provider editor", () => {
    render(<CommonConfigEditor value="{}" onChange={vi.fn()} />, {
      wrapper: isolationWrapper("claude"),
    });
    expect(
      screen.getByText(/everything else you change here is saved for this/),
    ).toBeInTheDocument();
  });
});
