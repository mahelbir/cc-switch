import { invoke } from "@tauri-apps/api/core";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import {
  settingsIsolationAppsKey,
  useSettingsIsolationApps,
} from "@/hooks/useSettingsIsolation";
import type { AppId } from "@/lib/api";
import { toast } from "@/lib/toast";
import { extractErrorMessage } from "@/utils/errorUtils";
import { SettingsSwitchRow } from "./SettingsLayout";

const ISOLATION_APPS: readonly AppId[] = [
  "claude",
  "codex",
  "gemini",
  "grokbuild",
  "agy",
];

const ISOLATION_TEXT = {
  en: {
    label: "Separate settings for each provider",
    help: "Each provider gets its own settings file. A plugin, env variable or theme you change stays with the provider you are using. When you turn this on, every provider starts with your current settings. MCP servers stay shared. It works in Direct mode only, and open sessions need a restart to pick up the new settings. “Open terminal” on another provider's card still uses the settings of the current provider.",
    failed: "Could not change separate settings",
  },
  tr: {
    label: "Her sağlayıcıya ayrı ayarlar",
    help: "Her sağlayıcının kendi ayar dosyası olur. Değiştirdiğiniz eklenti, env veya tema yalnızca kullandığınız sağlayıcıda kalır. Bu seçeneği açtığınızda bütün sağlayıcılar bugünkü ayarlarınızla başlar. MCP sunucuları ortak kalır. Yalnızca Doğrudan modda çalışır. Açık oturumların yeni ayarları alması için oturumu yeniden başlatın. Başka bir sağlayıcının kartındaki “Terminal aç” seçeneği yine o an kullandığınız sağlayıcının ayarlarını kullanır.",
    failed: "Ayrı ayarlar seçeneği değiştirilemedi",
  },
};

export function SettingsIsolationSwitch({ app }: { app: AppId }) {
  const { i18n } = useTranslation();
  const queryClient = useQueryClient();
  const text = i18n?.language?.startsWith("tr")
    ? ISOLATION_TEXT.tr
    : ISOLATION_TEXT.en;
  const supported = ISOLATION_APPS.includes(app);

  const enabledApps = useSettingsIsolationApps(supported);
  const saveEnabled = useMutation({
    mutationFn: (enabled: boolean) =>
      invoke<void>("set_settings_isolation_enabled", { app, enabled }),
    onError: (error) =>
      toast.error(text.failed, { description: extractErrorMessage(error) }),
    onSettled: () =>
      queryClient.invalidateQueries({ queryKey: settingsIsolationAppsKey }),
  });

  if (!supported) return null;

  return (
    <SettingsSwitchRow
      label={text.label}
      help={{ title: text.label, body: text.help }}
      checked={enabledApps.data?.includes(app) ?? false}
      disabled={!enabledApps.isSuccess || saveEnabled.isPending}
      onCheckedChange={(enabled) => saveEnabled.mutate(enabled)}
    />
  );
}
