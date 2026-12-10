import { buildLemmaChart, buildProofChart, buildReport, renderFlow } from "./backends.ts";
import {
  type BudgetedBlocks, type CompileOutput, type Facts, hasSubtreeMark, type LeanCompileOptions,
  type ProofTree, type RootDrawn, spanContainsPlace, type Verdict,
} from "./ir.ts";
import {
  analyzeProofMarks, analyzeTrust, applyLemmaView, attribute, budgetBlocks, budgetLemmas,
  buildBlocks, checkAxioms, checkTree, contract, foldSiblings, inlineBlocks, reduceLemmas,
} from "./passes.ts";

export function compileLean(facts: Facts, options: LeanCompileOptions = {}): CompileOutput {
  const { view, tactics = false } = options, contracted = contract(facts);
  checkAxioms({ facts, graph: contracted });
  const initialTrust = analyzeTrust(contracted), applied = applyLemmaView({ graph: contracted, trust: initialTrust, view });
  if (applied.hiddenCount > 0) checkAxioms({ facts, graph: applied.graph });
  const trust = applied.hiddenCount > 0 ? analyzeTrust(applied.graph) : initialTrust, reduced = reduceLemmas({ graph: applied.graph, trust });
  checkAxioms({ facts, graph: reduced });
  const budgetedLemmas = budgetLemmas({ graph: reduced, trust });
  const lemmasMmd = renderFlow(buildLemmaChart({
    budgeted: budgetedLemmas, trust, facts, hiddenByView: applied.hiddenCount,
    view, viewLabels: applied.labels, viewGroups: applied.groups,
  }));
  let tree: ProofTree | undefined, allBlocks: RootDrawn[] | undefined, budgetedProof: BudgetedBlocks | undefined, proofMmd: string | undefined;
  let hasOpenGoals = false, hasProofFindings = false;
  const hasErrors = facts.messages.some((m) => m.severity === "error" && spanContainsPlace(facts.targetSpan, m.at));
  const targetHasDoubt = trust.paths.length > 0 || (trust.below.get(facts.target)?.length ?? 0) > 0;
  if (facts.script && facts.script.roots.length > 0 && facts.script.steps.length > 0) {
    tree = attribute(facts.script);
    checkTree({ script: facts.script, tree });
    const { roots: marked, unattributedDoubt } = analyzeProofMarks({ roots: buildBlocks(tree), script: facts.script, tree, facts, trust: initialTrust });
    allBlocks = foldSiblings({ roots: inlineBlocks({ roots: marked, script: facts.script }), script: facts.script });
    budgetedProof = budgetBlocks({ roots: allBlocks });
    hasOpenGoals = budgetedProof.roots.some((r) => hasSubtreeMark(r.block, "open"));
    hasProofFindings = budgetedProof.roots.some((r) => hasSubtreeMark(r.block));
    proofMmd = renderFlow(buildProofChart({
      budgeted: budgetedProof, script: facts.script, facts, graph: contracted,
      targetClean: !targetHasDoubt && !hasErrors && !hasOpenGoals && !hasProofFindings, allowProven: !unattributedDoubt, tactics, view,
    }));
  }
  const reasons: string[] = [];
  if (trust.paths.length > 0) reasons.push(`${trust.paths.length} unproven ${trust.paths.length === 1 ? "path" : "paths"}`);
  if (hasOpenGoals) reasons.push("open goals");
  if (hasErrors) reasons.push("failing steps");
  if (hasProofFindings && reasons.length === 0) reasons.push("unproven proof steps");
  const verdict: Verdict = { clean: !targetHasDoubt && !hasErrors && !hasOpenGoals && !hasProofFindings, reasons };
  const report = buildReport({
    facts, graph: reduced, budgetedLemmas, trust, verdict, hiddenByView: applied.hiddenCount,
    script: facts.script, tree, allBlocks, budgetedBlocks: budgetedProof,
  });
  const files = new Map<string, string>([["report.md", report], ["lemmas.mmd", lemmasMmd]]);
  if (proofMmd !== undefined) files.set("proof.mmd", proofMmd);
  files.set("facts.json", JSON.stringify(facts, null, 2));
  return { report, files, exit: verdict.clean ? 0 : 1 };
}
