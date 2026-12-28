import { useState } from "react";
import { SETTINGS_TABS, type SettingsTabKey, useSettingsTab } from "../lib/settingsTabs";
import AccountSection from "./AccountSection";
import AgentSection from "./AgentSection";
import AppearanceSection from "./AppearanceSection";
import ApprovalsList from "./ApprovalsList";
import BrowserHistorySection from "./BrowserHistorySection";
import ChatBudgetSection from "./ChatBudgetSection";
import CodeModeSection from "./CodeModeSection";
import ComplexityModelSection from "./ComplexityModelSection";
import CustomProviderSection from "./CustomProviderSection";
import DecisionModelSection from "./DecisionModelSection";
import DevicesSection from "./DevicesSection";
import DiagnosticsSection from "./DiagnosticsSection";
import DiskSection from "./DiskSection";
import EmbeddingsSection from "./EmbeddingsSection";
import FactoryContainersSection from "./FactoryContainersSection";
import FactoryLinesSection from "./FactoryLinesSection";
import ImprovementsSection from "./ImprovementsSection";
import IntegrationSettingsSection from "./IntegrationSettingsSection";
import JobsSection from "./JobsSection";
import KeepAwakeSettings from "./KeepAwakeSettings";
import KeychainSection from "./KeychainSection";
import McpEndpointSection from "./McpEndpointSection";
import McpServerSection from "./McpServerSection";
import ModelCatalogSection from "./ModelCatalogSection";
import MutationTestingSection from "./MutationTestingSection";
import OffloadSection from "./OffloadSection";
import PrModelSection from "./PrModelSection";
import PrReviewSection from "./PrReviewSection";
import ReposSection from "./ReposSection";
import ReviewPrepSection from "./ReviewPrepSection";
import SecretBackendSection from "./SecretBackendSection";
import SecurityKeysSection from "./SecurityKeysSection";
import SpecialistSection from "./SpecialistSection";
import TelegramSection from "./TelegramSection";
import TerminalSection from "./TerminalSection";
import ToolManagerSection from "./ToolManagerSection";
import VoiceSection from "./VoiceSection";
import WipSection from "./WipSection";

/**
 * The Settings tab — where the user configures credentials, custom LLM
 * providers, MCP servers, and tool policies. Health/status indicators stay on
 * the Dashboard tab. Sections are grouped into tabs so each one stays
 * self-contained and the page doesn't become an ever-growing scroll.
 */
export default function SettingsPanel({
  requestedTab = null,
  onRequestConsumed,
}: {
  /** A tab to switch to, asked for by a `yarvis://settings/...` link or the setup guide. */
  requestedTab?: SettingsTabKey | null;
  onRequestConsumed?: () => void;
} = {}) {
  const [active, select] = useSettingsTab(requestedTab, onRequestConsumed);
  // The Models list shows custom providers' models, so it reloads when one changes.
  const [providerRevision, setProviderRevision] = useState(0);
  // The repo forms hold a copy of each repo, so they reload when an import changes one.
  const [reposRevision, setReposRevision] = useState(0);
  const [specialistsCreated, setSpecialistsCreated] = useState(0);

  return (
    <div className="space-y-5">
      <nav className="flex gap-1 border-b border-zinc-800">
        {SETTINGS_TABS.map((tab) => (
          <button
            key={tab.key}
            onClick={() => select(tab.key)}
            className={`-mb-px border-b-2 px-3 py-2 text-sm ${
              active === tab.key
                ? "border-sky-500 text-zinc-100"
                : "border-transparent text-zinc-500 hover:text-zinc-300"
            }`}
          >
            {tab.label}
          </button>
        ))}
      </nav>

      {active === "credentials" && (
        <div className="space-y-5">
          <SecretBackendSection />
          <KeychainSection />
          <IntegrationSettingsSection />
        </div>
      )}
      {active === "providers" && (
        <div className="space-y-5">
          <ModelCatalogSection revision={providerRevision} />
          <CustomProviderSection onChanged={() => setProviderRevision((n) => n + 1)} />
        </div>
      )}
      {active === "tools" && (
        <div className="space-y-5">
          <DecisionModelSection />
          <McpServerSection />
          <McpEndpointSection />
          <ToolManagerSection />
        </div>
      )}
      {active === "repos" && (
        <div className="space-y-5">
          <ReposSection key={reposRevision} />
          <AgentSection />
          <FactoryLinesSection onReposChanged={() => setReposRevision((n) => n + 1)} />
          <FactoryContainersSection />
          <TerminalSection />
          <DiskSection />
        </div>
      )}
      {active === "assistant" && (
        <div className="space-y-5">
          <ChatBudgetSection />
          <CodeModeSection />
          <ComplexityModelSection />
          <OffloadSection />
          <ImprovementsSection onCreated={() => setSpecialistsCreated((n) => n + 1)} />
          {/* Remounted when a suggested specialist is created, so the list shows it. */}
          <SpecialistSection key={specialistsCreated} />
          <JobsSection />
          <KeepAwakeSettings />
          <BrowserHistorySection />
        </div>
      )}
      {active === "prs" && (
        <div className="space-y-5">
          <PrReviewSection />
          <PrModelSection />
          <ReviewPrepSection />
          <MutationTestingSection />
        </div>
      )}
      {active === "voice" && <VoiceSection />}
      {active === "embeddings" && <EmbeddingsSection />}
      {active === "telegram" && <TelegramSection />}
      {active === "wip" && <WipSection />}
      {active === "devices" && (
        <div className="space-y-5">
          <ApprovalsList />
          <AccountSection />
          <DevicesSection />
          <SecurityKeysSection />
        </div>
      )}
      {active === "appearance" && <AppearanceSection />}
      {active === "diagnostics" && <DiagnosticsSection />}
    </div>
  );
}
