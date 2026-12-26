/**
 * Runtime model-manager factories for catalog providers. Everything else a
 * provider entry carries — default model, env keys, discovery wiring, seed
 * rows — is authored in `src/compat/rules/providers/<id>.kdl` and read from
 * the compiled entry (`src/compat/providers.ts`); this table holds only the
 * code half. Providers without a factory (`amazon-bedrock`, `azure`,
 * `gitlab-duo`, MiniMax, and the bespoke OAuth-driven manager
 * `openai-codex` built by the coding-agent runtime) still have a KDL entry
 * but no runtime discovery here.
 */
import { providerEntries } from "../compat/providers";
import type { ModelManagerOptions } from "../model-manager";
import type { Api } from "../types";
import type { ModelManagerConfig, ProviderDescriptor } from "./descriptor-types";
import { googleModelManagerOptions, googleVertexModelManagerOptions } from "./google";
import { ollamaCloudModelManagerOptions } from "./ollama";
import {
	alibabaTokenPlanModelManagerOptions,
	anthropicModelManagerOptions,
	bedrockMantleModelManagerOptions,
	clinePassModelManagerOptions,
	commandCodeModelManagerOptions,
	deepinfraModelManagerOptions,
	firepassModelManagerOptions,
	fireworksModelManagerOptions,
	githubCopilotModelManagerOptions,
	kimiCodeModelManagerOptions,
	litellmModelManagerOptions,
	moonshotModelManagerOptions,
	museCodeModelManagerOptions,
	openaiModelManagerOptions,
	opencodeGoModelManagerOptions,
	opencodeZenModelManagerOptions,
	openrouterModelManagerOptions,
	simpleCompatModelManagerOptions,
	syntheticModelManagerOptions,
	umansModelManagerOptions,
	xaiModelManagerOptions,
	xaiOAuthModelManagerOptions,
	zaiModelManagerOptions,
	zenmuxModelManagerOptions,
	zhipuCodingPlanModelManagerOptions,
} from "./openai-compat";
import {
	cursorModelManagerOptions,
	devinModelManagerOptions,
	factoryDroidModelManagerOptions,
	localModelManagerOptions,
	webModelManagerOptions,
} from "./special";

type ModelManagerFactory = (config: ModelManagerConfig) => ModelManagerOptions<Api>;

const SIMPLE_PROVIDER_IDS = [
	"alibaba-coding-plan",
	"cloudflare-ai-gateway",
	"deepseek",
	"groq",
	"kilo",
	"meta",
	"nanogpt",
	"nvidia",
	"together",
	"venice",
	"vllm",
] as const;

const MODEL_MANAGER_FACTORIES: Readonly<Partial<Record<string, ModelManagerFactory>>> = {
	...Object.fromEntries(
		SIMPLE_PROVIDER_IDS.map(id => [id, (config: ModelManagerConfig) => simpleCompatModelManagerOptions(id, config)]),
	),
	"alibaba-token-plan": config => alibabaTokenPlanModelManagerOptions(config),
	anthropic: config => anthropicModelManagerOptions(config),
	"bedrock-mantle": config => bedrockMantleModelManagerOptions(config),
	"cline-pass": config => clinePassModelManagerOptions(config),
	commandcode: config => commandCodeModelManagerOptions(config),
	cursor: config => cursorModelManagerOptions(config),
	deepinfra: config => deepinfraModelManagerOptions(config),
	devin: config => devinModelManagerOptions(config),
	"factory-droid": config => factoryDroidModelManagerOptions(config),
	firepass: config => firepassModelManagerOptions(config),
	fireworks: config => fireworksModelManagerOptions(config),
	"github-copilot": config => githubCopilotModelManagerOptions(config),
	google: config => googleModelManagerOptions(config),
	"google-vertex": config => googleVertexModelManagerOptions(config),
	"kimi-code": config => kimiCodeModelManagerOptions(config),
	"kimi-code-global": config => kimiCodeModelManagerOptions(config, "kimi-code-global"),
	litellm: config => litellmModelManagerOptions(config),
	local: () => localModelManagerOptions(),
	moonshot: config => moonshotModelManagerOptions(config),
	"muse-code": config => museCodeModelManagerOptions(config),
	"ollama-cloud": config => ollamaCloudModelManagerOptions(config),
	openai: config => openaiModelManagerOptions(config),
	"opencode-go": config => opencodeGoModelManagerOptions(config),
	"opencode-zen": config => opencodeZenModelManagerOptions(config),
	openrouter: config => openrouterModelManagerOptions(config),
	synthetic: config => syntheticModelManagerOptions(config),
	umans: config => umansModelManagerOptions(config),
	web: () => webModelManagerOptions(),
	xai: config => xaiModelManagerOptions(config),
	"xai-oauth": config => xaiOAuthModelManagerOptions(config),
	zai: config => zaiModelManagerOptions(config),
	zenmux: config => zenmuxModelManagerOptions(config),
	"zhipu-coding-plan": config => zhipuCodingPlanModelManagerOptions(config),
};

/**
 * Runtime model-discovery descriptors: every catalog provider with a
 * model-manager factory, paired with its compiled KDL entry.
 */
export const PROVIDER_DESCRIPTORS: readonly ProviderDescriptor[] = Object.values(providerEntries()).flatMap(entry => {
	const createModelManagerOptions = MODEL_MANAGER_FACTORIES[entry.id];
	if (!createModelManagerOptions) return [];
	const discovery = entry.discovery;
	return [
		{
			providerId: entry.id,
			defaultModel: entry.defaultModel,
			createModelManagerOptions,
			allowUnauthenticated: entry.allowUnauthenticated,
			dynamicModelsAuthoritative: entry.dynamicModelsAuthoritative,
			skipCrossProviderReferenceFills: entry.skipCrossProviderReferenceFills,
			catalogDiscovery: discovery ? { ...discovery, envVars: discovery.envVars ?? entry.envVars ?? [] } : undefined,
		},
	];
});

/** Default model IDs for all known providers, from their KDL entries. */
export const DEFAULT_MODEL_PER_PROVIDER: Readonly<Record<string, string>> = Object.fromEntries(
	Object.values(providerEntries()).map(entry => [entry.id, entry.defaultModel] as const),
);
