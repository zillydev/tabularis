import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { ShieldCheck, Lock } from "lucide-react";
import { useSettings } from "../../../hooks/useSettings";
import {
  SettingRow,
  SettingSection,
  SettingToggle,
  SettingNumberInput,
} from "../../settings/SettingControls";
import type { McpAccessLevel } from "../../../contexts/SettingsContext";

interface ConnectionItem {
  id: string;
  name: string;
}

const LEVELS: { value: McpAccessLevel; labelKey: string }[] = [
  { value: "read_only", labelKey: "mcp.safety.levelReadOnly" },
  { value: "approve_writes", labelKey: "mcp.safety.levelApproveWrites" },
  { value: "approve_all", labelKey: "mcp.safety.levelApproveAll" },
  { value: "full_access", labelKey: "mcp.safety.levelFullAccess" },
];

const SELECT_CLASS =
  "bg-elevated border border-strong rounded px-2 py-1 text-xs text-primary focus:border-blue-500/70 focus:outline-none";

/// Settings block embedded in McpModal: a single per-connection MCP access
/// policy (consolidates the former read-only + approval-mode controls) plus
/// the orthogonal approval-UX knobs.
export function McpSafetySection() {
  const { t } = useTranslation();
  const { settings, updateSetting } = useSettings();
  const [connections, setConnections] = useState<ConnectionItem[]>([]);

  useEffect(() => {
    invoke<ConnectionItem[]>("get_connections")
      .then((list) => setConnections(list.map((c) => ({ id: c.id, name: c.name }))))
      .catch(() => setConnections([]));
  }, []);

  const accessDefault = settings.mcpAccessDefault ?? "approve_writes";
  const overrides = settings.mcpAccessOverrides ?? {};
  const approvalTimeout = settings.mcpApprovalTimeoutSeconds ?? 120;
  const preflightExplain = settings.mcpPreflightExplain ?? true;
  const approvalAlwaysOnTop = settings.mcpApprovalAlwaysOnTop ?? true;
  const approvalNotifySound = settings.mcpApprovalNotifySound ?? true;

  const setOverride = (id: string, value: string) => {
    const next: Record<string, McpAccessLevel> = { ...overrides };
    if (value === "") {
      delete next[id];
    } else {
      next[id] = value as McpAccessLevel;
    }
    updateSetting("mcpAccessOverrides", next);
  };

  return (
    <>
      <SettingSection
        title={t("mcp.safety.accessTitle")}
        icon={<Lock size={14} className="text-yellow-400" />}
      >
        <SettingRow
          label={t("mcp.safety.accessDefault")}
          description={t("mcp.safety.accessDefaultDesc")}
        >
          <select
            className={SELECT_CLASS}
            value={accessDefault}
            onChange={(e) =>
              updateSetting("mcpAccessDefault", e.target.value as McpAccessLevel)
            }
          >
            {LEVELS.map((l) => (
              <option key={l.value} value={l.value}>
                {t(l.labelKey)}
              </option>
            ))}
          </select>
        </SettingRow>

        {connections.length > 0 && (
          <SettingRow
            label={t("mcp.safety.accessOverrides")}
            description={t("mcp.safety.accessOverridesDesc")}
            vertical
          >
            <div className="space-y-1.5 max-h-48 overflow-auto pr-2">
              {connections.map((c) => (
                <div
                  key={c.id}
                  className="flex items-center justify-between gap-2 text-sm"
                >
                  <span className="font-mono text-xs text-secondary truncate">
                    {c.name}
                  </span>
                  <select
                    className={SELECT_CLASS}
                    value={overrides[c.id] ?? ""}
                    onChange={(e) => setOverride(c.id, e.target.value)}
                  >
                    <option value="">{t("mcp.safety.levelUseDefault")}</option>
                    {LEVELS.map((l) => (
                      <option key={l.value} value={l.value}>
                        {t(l.labelKey)}
                      </option>
                    ))}
                  </select>
                </div>
              ))}
            </div>
          </SettingRow>
        )}
      </SettingSection>

      <SettingSection
        title={t("mcp.safety.approvalTitle")}
        icon={<ShieldCheck size={14} className="text-purple-400" />}
      >
        <SettingRow
          label={t("mcp.safety.approvalTimeout")}
          description={t("mcp.safety.approvalTimeoutDesc")}
        >
          <SettingNumberInput
            value={approvalTimeout}
            onChange={(v) => updateSetting("mcpApprovalTimeoutSeconds", v ?? 120)}
            min={10}
            max={600}
            suffix={t("settings.seconds")}
            fallback={120}
          />
        </SettingRow>

        <SettingRow
          label={t("mcp.safety.preflightExplain")}
          description={t("mcp.safety.preflightExplainDesc")}
        >
          <SettingToggle
            checked={preflightExplain}
            onChange={(v) => updateSetting("mcpPreflightExplain", v)}
          />
        </SettingRow>

        <SettingRow
          label={t("mcp.safety.approvalAlwaysOnTop")}
          description={t("mcp.safety.approvalAlwaysOnTopDesc")}
        >
          <SettingToggle
            checked={approvalAlwaysOnTop}
            onChange={(v) => updateSetting("mcpApprovalAlwaysOnTop", v)}
          />
        </SettingRow>

        <SettingRow
          label={t("mcp.safety.approvalNotifySound")}
          description={t("mcp.safety.approvalNotifySoundDesc")}
        >
          <SettingToggle
            checked={approvalNotifySound}
            onChange={(v) => updateSetting("mcpApprovalNotifySound", v)}
          />
        </SettingRow>
      </SettingSection>
    </>
  );
}
