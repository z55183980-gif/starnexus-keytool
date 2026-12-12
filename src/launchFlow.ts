import type { ApplyRequest, ApplyResult, Environment, LaunchMode, LaunchRequest, ModelInfo, ToolId } from "./types";

interface Dependencies {
  validateLaunch: (req: LaunchRequest) => Promise<void>;
  checkClientVersion?: (target: "codex-cli", ignoreProxy: boolean, latest: boolean) => Promise<{ verifiedBuiltin?: boolean }>;
  scanEnvironment: (baseUrl: string, tools?: (ToolId | "claude-cli" | "claude-desktop")[], preferredProfileId?: string) => Promise<Environment>;
  applyConfig: (req: ApplyRequest) => Promise<ApplyResult>;
  revertToOfficial: (codex: boolean, claude: boolean, claudeDesktop: boolean) => Promise<string>;
  launchClient: (req: LaunchRequest) => Promise<{ message: string }>;
}

/** Shared by the button state and the fresh check immediately before launch. */
export function configurationMatches(
  tool: ToolId, mode: LaunchMode, service: string, env: Environment | null,
  model: string, reasoningEffort: string,
): boolean {
  if (service === "current") return true;
  if (!env) return false;
  const current = env[tool === "claude" && mode === "desktop" ? "claudeDesktop" : tool];
  if (service === "official") return ["official", "unconfigured"].includes(current.configurationStatus);
  if (tool === "codex" && mode === "desktop" && (env.codex.builtinRelay || env.codex.catalogReady === false)) return false;
  return current.configurationStatus === "configured" && current.activeProfileId === service
    && (current.currentModel ?? "") === model
    && (tool !== "codex" || env.codex.currentReasoningEffort === reasoningEffort);
}

/** 桌面版 inferenceModels 应有的内容：所选模型在前（第一个是默认），再补网关上的其他模型；去重、去空。和后端 model_list_with 一致 */
export function desktopModels(request: Pick<ApplyRequest, "claudeModel" | "claudeOpusModel" | "claudeSonnetModel" | "claudeHaikuModel" | "claudeDesktopExtraModels">): string[] {
  const all = [...chosenDesktopModels(request), ...(request.claudeDesktopExtraModels ?? [])];
  return [...new Set(all.map(name => name?.trim()).filter((name): name is string => !!name))];
}

/** 用户选的默认模型和别名模型（去重、去空），也就是桌面版列表开头必须有的那几项 */
function chosenDesktopModels(request: Pick<ApplyRequest, "claudeModel" | "claudeOpusModel" | "claudeSonnetModel" | "claudeHaikuModel">): string[] {
  const all = [request.claudeModel, request.claudeOpusModel, request.claudeSonnetModel, request.claudeHaikuModel];
  return [...new Set(all.map(name => name?.trim()).filter((name): name is string => !!name))];
}

/**
 * 内置网关保留 Claude 系列；第三方还允许明确支持 Messages 的别名。
 * 列表跟着「模型管理」走：管理端开放或关闭一个模型，下次保存配置时菜单就跟着变，不用再改远程配置。
 */
export function gatewayClaudeModels(catalog: ModelInfo[] | null | undefined, custom = false): string[] {
  const models = new Set<string>();
  for (const model of catalog ?? []) {
    const id = model.id.trim();
    const messages = model.endpoints?.includes("messages");
    if (!id || (model.endpoints?.length && !messages)) continue;
    if (id.startsWith("claude-") || (custom && messages)) models.add(id);
  }
  return [...models];
}

export function fallbackClaudeMenu(current: Environment["claudeDesktop"], profileId: string, defaults: string[]): string[] {
  if (current?.configurationStatus === "configured" && current.activeProfileId === profileId && current.configuredModels?.length) {
    return current.configuredModels;
  }
  return defaults;
}

/** Launch is read-only, including tray launches. Changes require a separate save. */
export async function launchWithConfiguration(
  tool: ToolId, mode: LaunchMode, service: string, directory: string,
  applyRequest: ApplyRequest,
  dependencies: Dependencies,
): Promise<{ message: string }> {
  const req: LaunchRequest = { target: `${tool}-${mode}`, directory, service };
  await dependencies.validateLaunch(req);
  if (mode === "desktop" && service === "current") return dependencies.launchClient(req);
  await prepareConfiguration(tool, mode, service, applyRequest, dependencies, false, () => {});
  return dependencies.launchClient(req);
}

/** Save and verify only. Installation and working directory are launch concerns. */
export async function saveLaunchConfiguration(
  tool: ToolId, mode: LaunchMode, service: string, applyRequest: ApplyRequest,
  dependencies: Dependencies, onConfigured: (result: ApplyResult) => void,
): Promise<void> {
  if (service === "current") return;
  await prepareConfiguration(tool, mode, service, applyRequest, dependencies, true, onConfigured);
}

async function prepareConfiguration(
  tool: ToolId, mode: LaunchMode, service: string, applyRequest: ApplyRequest,
  dependencies: Dependencies, allowWrite: boolean, onConfigured: (result: ApplyResult) => void,
): Promise<void> {
  const claudeDesktop = tool === "claude" && mode === "desktop";
  const slot = claudeDesktop ? "claudeDesktop" : tool;
  const request: ApplyRequest = {
    ...applyRequest,
    configureCodex: tool === "codex",
    codexDesktop: tool === "codex" && mode === "desktop",
    configureClaude: tool === "claude" && !claudeDesktop,
    configureClaudeDesktop: claudeDesktop,
  };
  const scan = () => dependencies.scanEnvironment(request.baseUrl, [tool === "claude" ? `claude-${mode}` : tool], service);
  const env = await scan();
  const current = env[slot];
  if (current.configurationStatus === "broken") throw new Error("配置文件需要修复，请到密钥页查看详情后再启动");
  if (service === "current") return;
  const expectedModel = tool === "codex" ? request.model : claudeDesktop
    ? desktopModels(request)[0] ?? "" : request.claudeModel;
  let independent = request.conservative;
  if (tool === "codex" && mode === "cli" && service !== "official" && env.codex.builtinRelay && !independent) {
    const version = await dependencies.checkClientVersion?.("codex-cli", request.ignoreProxy, false).catch(() => null);
    independent = !version?.verifiedBuiltin;
  }
  const matches = (value: Environment) => {
    if (!configurationMatches(tool, mode, service, value, expectedModel, request.reasoningEffort)) return false;
    if (service === "official") return true;
    if (tool === "codex") return !(independent && value.codex.builtinRelay);
    if (!claudeDesktop && request.claudeGatewayDiscovery && value.claude.gatewayDiscovery === false) return false;
    const actual = value[claudeDesktop ? "claudeDesktop" : "claude"].configuredModels;
    const aliases = [request.claudeOpusModel, request.claudeSonnetModel, request.claudeHaikuModel].map(name => name || "");
    if (!actual) return true;
    // 桌面版只启动不保存时，菜单里补的网关模型有出入不拦（管理端随时会开关模型，体检 D6 会提示修复）；
    // 默认模型和别名必须对得上。保存时整份列表都要一致，不一致就重写
    if (claudeDesktop && !allowWrite) {
      const chosen = chosenDesktopModels(request);
      return JSON.stringify(actual.slice(0, chosen.length)) === JSON.stringify(chosen);
    }
    const expected = claudeDesktop ? desktopModels(request) : aliases;
    return JSON.stringify(actual) === JSON.stringify(expected);
  };
  // Explicit saves refresh the gateway menu even when the default model is unchanged.
  const syncCatalog = allowWrite && request.codexDesktop && service !== "official";
  if (!syncCatalog && matches(env)) return;
  if (!allowWrite) throw new Error("配置尚未保存或已发生变化，请先保存并写入配置，再启动");

  if (service === "official") {
    if (!["official", "unconfigured"].includes(current.configurationStatus)) {
      const backupId = await dependencies.revertToOfficial(tool === "codex", request.configureClaude, claudeDesktop);
      if (backupId) onConfigured({ backupId, paths: [], warnings: [], wroteCodexConfig: tool === "codex", wroteCodexAuth: false, wroteClaudeSettings: request.configureClaude, wroteClaudeDesktop: claudeDesktop });
    }
    const verified = (await scan())[slot];
    if (!["official", "unconfigured"].includes(verified.configurationStatus)) throw new Error("仍检测到自定义服务或外部认证覆盖，已停止启动。请检查配置详情，或明确选择沿用当前配置。");
  } else {
    const result = await dependencies.applyConfig(request);
    onConfigured(result);
    const verifiedEnv = await scan();
    if (request.codexDesktop && result.catalogPending) {
      throw new Error(result.warnings.join(" ") || "Codex 模型目录尚未同步");
    }
    if (!matches(verifiedEnv)) {
      throw new Error("配置已写入，但仍有外部配置或认证覆盖，已停止启动。请查看配置详情；本次修改可撤销。");
    }
  }
}
