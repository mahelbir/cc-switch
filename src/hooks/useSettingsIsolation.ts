import { useContext, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import { QueryClientContext, useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import type { AppId } from "@/lib/api";
import { queryClient } from "@/lib/query/queryClient";

export const settingsIsolationAppsKey = ["settings-isolation-apps"] as const;

const ISOLATED_TEXT = {
  en: {
    keyFields:
      "Provider fields such as the endpoint, key and model follow the provider. Separate settings are on, so in Direct mode everything else you change here is saved for this provider only. MCP servers stay shared.",
    agyKeyFields:
      "gateway, models and caCertPath come from the options above; edits to them here are not saved. Separate settings are on, so in Direct mode everything else you change here is saved for this provider only; the desktop app picks it up after a restart.",
    inactiveFields:
      "Saved in this provider by an older version; switching no longer applies them. Click one to add it above. Separate settings are on, so in Direct mode it is saved for this provider only.",
    hideAttribution:
      "Commits and PRs created by Claude Code no longer carry the Co-Authored-By trailer or the session link. Separate settings are on, so in Direct mode this applies to this provider only.",
    effortMax:
      "Runs Claude Code sessions at max, its deepest thinking level. Separate settings are on, so in Direct mode this applies to this provider only.",
  },
  tr: {
    keyFields:
      "Uç nokta, anahtar ve model gibi sağlayıcı alanları sağlayıcıyı takip eder. Ayrı ayarlar açık olduğu için Doğrudan modda burada değiştirdiğiniz diğer her şey yalnızca bu sağlayıcıya kaydedilir. MCP sunucuları ortak kalır.",
    agyKeyFields:
      "gateway, models ve caCertPath yukarıdaki seçeneklerden gelir; burada yaptığınız değişiklikler bu alanlar için kaydedilmez. Ayrı ayarlar açık olduğu için Doğrudan modda diğer her şey yalnızca bu sağlayıcıya kaydedilir. Masaüstü uygulaması değişiklikleri yeniden başlatınca alır.",
    inactiveFields:
      "Bu sağlayıcıya daha eski bir sürümle kaydedilmiş; geçiş artık bunları uygulamıyor. Yukarıya eklemek için birini tıklayın. Ayrı ayarlar açık olduğu için Doğrudan modda yalnızca bu sağlayıcıya kaydedilir.",
    hideAttribution:
      "Claude Code'un oluşturduğu commit'ler ve PR'ler artık Co-Authored-By satırını ve oturum bağlantısını taşımaz. Ayrı ayarlar açık olduğu için Doğrudan modda yalnızca bu sağlayıcıda geçerlidir.",
    effortMax:
      "Claude Code oturumlarını en derin düşünme seviyesi olan max ile çalıştırır. Ayrı ayarlar açık olduğu için Doğrudan modda yalnızca bu sağlayıcıda geçerlidir.",
  },
};

const ISOLATED_TEXT_NAMES: Record<string, keyof typeof ISOLATED_TEXT.en> = {
  "claudeConfig.keyFieldsHint": "keyFields",
  "codexConfig.keyFieldsHint": "keyFields",
  "geminiConfig.keyFieldsHint": "keyFields",
  "grokBuild.keyFieldsHint": "keyFields",
  "provider.form.agy.keyFieldsHint": "agyKeyFields",
  "claudeConfig.inactiveFieldsHint": "inactiveFields",
  "geminiConfig.inactiveFieldsHint": "inactiveFields",
  "claudeConfig.hideAttributionHelp": "hideAttribution",
  "claudeConfig.effortMaxHelp": "effortMax",
};

export function useSettingsIsolationApps(enabled = true) {
  const contextClient = useContext(QueryClientContext);
  return useQuery(
    {
      queryKey: settingsIsolationAppsKey,
      queryFn: () => invoke<AppId[]>("get_settings_isolation_apps"),
      enabled,
    },
    contextClient ?? queryClient,
  );
}

export function useIsolatedTranslation(app: AppId) {
  const { t, i18n } = useTranslation();
  const { data: enabledApps } = useSettingsIsolationApps();
  const isolated = enabledApps?.includes(app) ?? false;
  const language = i18n?.language?.startsWith("tr") ? "tr" : "en";
  const isolatedT = useMemo(
    () =>
      new Proxy(t, {
        apply(translate, thisArg, translateArgs) {
          const textName = ISOLATED_TEXT_NAMES[translateArgs[0]];
          return textName
            ? ISOLATED_TEXT[language][textName]
            : Reflect.apply(translate, thisArg, translateArgs);
        },
      }),
    [language, t],
  );
  return { t: isolated ? isolatedT : t };
}
