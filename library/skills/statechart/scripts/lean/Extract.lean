import Lean

open Lean Elab

private def kindStr : ConstantInfo → String
  | .axiomInfo _ => "axiom" | .defnInfo _ => "def" | .thmInfo _ => "theorem"
  | .opaqueInfo _ => "opaque" | .quotInfo _ => "quot" | .inductInfo _ => "inductive"
  | .ctorInfo _ => "constructor" | .recInfo _ => "recursor"

private def opt [ToJson α] : Option α → Json | some x => toJson x | none => .null
private def kv [ToJson α] (k : String) (v : α) : String × Json := (k, toJson v)
private def spanJson (sL sC eL eC : Nat) : Json := .mkObj [kv "line" sL, kv "column" sC, kv "endLine" eL, kv "endColumn" eC]
private def placeJson (l c : Nat) : Json := .mkObj [kv "line" l, kv "column" c]
private def runCore (ctx : Core.Context) (env : Environment) (x : CoreM α) : IO α := x.toIO' ctx { env }
private def sortedNames (ns : NameSet) : Array String := ns.toArray.qsort Name.lt |>.map Name.toString

private partial def walkExpr {σ} (onNode : Expr → StateM σ Bool) (e : Expr) : StateM σ Unit := do
  if !(← onNode e) then return
  match e with
  | .app f a => walkExpr onNode f; walkExpr onNode a
  | .lam _ d b _ | .forallE _ d b _ => walkExpr onNode d; walkExpr onNode b
  | .letE _ t v b _ => walkExpr onNode t; walkExpr onNode v; walkExpr onNode b
  | .mdata _ b | .proj _ _ b => walkExpr onNode b
  | _ => pure ()

private abbrev SorryHit := Bool × Option (Nat × Nat)

private structure ScanState where
  visited : Std.HashSet Expr := {}
  visitedMVar : Std.HashSet MVarId := {}
  consts : NameSet := {}
  sorries : Array SorryHit := #[]
  hasSyn : Bool := false
  hasUser : Bool := false

private def followMVar (mctx : MetavarContext) (m : MVarId) : Option Expr :=
  mctx.eAssignment.find? m <|> (mctx.dAssignment.find? m |>.map fun d => mkMVar d.mvarIdPending)

private partial def scanExpr (mctx? : Option (MetavarContext × Std.HashSet MVarId × MVarId)) (recordHits : Bool) (e : Expr)
    : StateM ScanState Unit :=
  walkExpr (fun cur => do
    if (← get).visited.contains cur then return false
    modify fun s => { s with visited := s.visited.insert cur }
    if cur.isAppOf ``sorryAx then
      let args := cur.getAppArgs; let syn := args.size ≥ 2 && args[1]!.isConstOf ``Bool.true
      modify fun s => { s with consts := s.consts.insert ``sorryAx, hasSyn := s.hasSyn || syn, hasUser := s.hasUser || !syn }
      if recordHits then
        if let some view := Meta.isLabeledSorry? cur then
          let at? := view.module?.map fun loc => (loc.range.pos.line, loc.range.pos.column)
          modify fun s => { s with sorries := s.sorries.push (syn, at?) }
          if args.size ≥ 1 then match args[0]! with | .forallE _ _ b _ => scanExpr none true b | ty => scanExpr none true ty
          for i in [3:args.size] do scanExpr none true args[i]!
        else
          modify fun s => { s with sorries := s.sorries.push (syn, none) }
          if args.size ≥ 1 then scanExpr none true args[0]!
          for i in [2:args.size] do scanExpr none true args[i]!
      return false
    match cur with
    | .const c _ =>
      if c == ``sorryAx then modify fun s => { s with consts := s.consts.insert ``sorryAx, hasUser := true, sorries := if recordHits then s.sorries.push (false, none) else s.sorries }
      else modify fun s => { s with consts := s.consts.insert c }
      return false
    | .mvar m =>
      if let some (mctx, goalSet, start) := mctx? then
        if m == start || (← get).visitedMVar.contains m then return false
        modify fun s => { s with visitedMVar := s.visitedMVar.insert m }
        if !goalSet.contains m then if let some v := followMVar mctx m then scanExpr mctx? false v
        return false
      return true
    | .proj typeName _ _ => modify fun s => { s with consts := s.consts.insert typeName }; return true
    | _ => return true) e

private def scanConstant (ci : ConstantInfo) : NameSet × Array SorryHit :=
  let (_, st) := (do
    scanExpr none true ci.type
    if let some v := ci.value? (allowOpaque := true) then scanExpr none true v
    match ci with
    | .inductInfo i => for c in i.ctors do modify fun s => { s with consts := s.consts.insert c }
    | .ctorInfo c => modify fun s => { s with consts := s.consts.insert c.induct }
    | .recInfo r => for n in r.all do modify fun s => { s with consts := s.consts.insert n }
    | _ => pure () : StateM ScanState Unit).run {}
  (st.consts, st.sorries)

private def isCompilerGeneratedThm (env : Environment) (n : Name) : CoreM Bool := do
  let u := privateToUserName n
  if u.hasMacroScopes || isReservedName env u || isAuxRecursor env n || isNoConfusion env n
      || Meta.isMatcherCore env n || (← Lean.isProjectionFn n) then return true
  if let .str parent s := u then
    if env.isConstructor parent && s ∈ ["injEq", "inj", "sizeOf_spec", "elim", "noConfusion"] then return true
    if let some (.inductInfo _) := env.find? parent then
      if s.startsWith "brecOn_" || s.startsWith "below_" || s ∈ [casesOnSuffix, recOnSuffix, brecOnSuffix, belowSuffix,
          "ndrec", "ndrecOn", "noConfusionType", "noConfusion", "ofNat", "toCtorIdx", "ctorIdx", "ctorElim", "ctorElimType"] then return true
  return false

private def classifyDecl (env : Environment) (target n : Name) (ci : ConstantInfo) : CoreM (Bool × Bool) := do
  if ci matches .axiomInfo _ then return (true, false)
  if ci matches .ctorInfo _ | .recInfo _ | .quotInfo _ then return (false, false)
  if n == target then return (true, false)
  if (← findDeclarationRanges? n).isNone then return (false, false)
  match ci with
  | .thmInfo _ => return (!(← isCompilerGeneratedThm env n), false)
  | .defnInfo _ | .opaqueInfo _ | .inductInfo _ =>
    let u := privateToUserName n
    return (false, !(u.isInternalDetail || (← isAutoDeclOrPrivate_Internal u) || isAuxRecursor env n
      || isNoConfusion env n || Meta.isMatcherCore env n || (← Lean.isProjectionFn n)))
  | _ => return (false, false)

private def ppType (env : Environment) (e : Expr) : IO String := do
  try return (← ((PrettyPrinter.ppExpr e : MetaM Format).run' : CoreM Format).toIO' { fileName := "<statechart>", fileMap := default } { env }).pretty 80
  catch _ => return toString e

private def resolveTarget (env : Environment) (query : String) : CoreM (Except String Name) := do
  let mut exact := #[]; let mut suffix := #[]; let mut cands := #[]
  for (n, ci) in env.constants.foldStage2 (fun acc n ci => acc.push (n, ci)) #[] do
    let u := (privateToUserName n).toString
    if n.toString == query || u == query then exact := exact.push n
    if (ci matches .axiomInfo _) || ((ci matches .thmInfo _) && (← findDeclarationRanges? n).isSome && !(← isCompilerGeneratedThm env n)) then
      cands := cands.push u; if u.endsWith ("." ++ query) then suffix := suffix.push n
  let ambig (xs : List String) := Except.error s!"ambiguous theorem name '{query}': {", ".intercalate (xs.mergeSort (· < ·))}"
  if exact.size == 1 then return .ok exact[0]!
  if exact.size > 1 then return ambig (exact.toList.map Name.toString)
  if suffix.size == 1 then return .ok suffix[0]!
  if suffix.size > 1 then return ambig (suffix.toList.map fun n => (privateToUserName n).toString)
  let sorted := cands.toList.eraseDups.mergeSort (· < ·)
  return .error s!"theorem '{query}' not found. Candidates: {if sorted.isEmpty then "(none)" else ", ".intercalate (sorted.take 20)}"

private def rangeContained (outer inner : Syntax.Range) : Bool :=
  outer.start.byteIdx ≤ inner.start.byteIdx && inner.stop.byteIdx ≤ outer.stop.byteIdx

private partial def unwrapParenTerm (stx : Syntax) : Syntax :=
  if stx.getKind == ``Lean.Parser.Term.paren && stx.getNumArgs == 3 then
    let i := stx.getArg 1
    if i.getKind ∈ [``Lean.Parser.Term.byTactic, ``Lean.Parser.Term.structInst, ``Lean.Parser.Term.paren] then unwrapParenTerm i else stx
  else stx

private def structInstArg? (rhs : Syntax) : Option Syntax :=
  if rhs.getKind == ``Lean.Parser.Term.structInst && rhs.getNumArgs >= 4 then some (rhs.getArg 2) else none

private partial def extractStructFieldEntries (stx : Syntax) (acc : Array (List Name × Option Syntax) := #[])
    : Array (List Name × Option Syntax) :=
  let k := stx.getKind
  if k == ``Lean.Parser.Term.structInstField then
    let path := if stx.getNumArgs > 0 then
      let lv := stx.getArg 0
      if lv.getKind == ``Lean.Parser.Term.structInstLVal && lv.getNumArgs >= 2 && (lv.getArg 1).getNumArgs == 0 then
        match lv.getArg 0 with | .ident _ _ fn _ => fn.eraseMacroScopes.components | _ => [] else [] else []
    let nested? := if stx.getNumArgs > 1 then (stx.getArg 1).getArgs.findSome? fun arg =>
      if arg.getKind == ``Lean.Parser.Term.structInstFieldDef && arg.getNumArgs > 0 then
        structInstArg? (unwrapParenTerm (arg.getArg (arg.getNumArgs - 1))) else none else none
    acc.push (path, nested?)
  else if k == ``Lean.Parser.Term.structInstFields || k == `null then stx.getArgs.foldl (fun a arg => extractStructFieldEntries arg a) acc
  else acc

private def projectFieldType (sName : Name) (dummy : Expr) (f : Name) : MetaM (Option Expr) := do
  try return some (← Meta.inferType (← Meta.mkProjection dummy f))
  catch _ =>
    let env ← getEnv
    let some ps := findField? env sName f | return none
    let some bp := getPathToBaseStructure? env ps sName | return none
    try let cur ← bp.foldlM (fun c p => Meta.mkAppM p #[c]) dummy; return some (← Meta.inferType (← Meta.mkProjection cur f))
    catch _ => return none

private partial def hasMissingStructFields (expectedType : Expr) (entries : Array (List Name × Option Syntax)) : MetaM Bool :=
  Meta.forallTelescopeReducing expectedType fun _ ret => do
    let ret ← Meta.whnf ret
    let some sName := ret.getAppFn.constName? | return false
    let env ← getEnv; if !isStructure env sName then return false
    let dummy ← Meta.mkFreshExprMVar ret
    let mut covered : NameSet := {}
    let mut dotted : Std.HashMap Name (Array (List Name × Option Syntax)) := {}
    let markField (cov : NameSet) (f : Name) : NameSet := match isSubobjectField? env sName f with
      | some ps => (getStructureFieldsFlattened env ps (includeSubobjectFields := false)).foldl (·.insert ·) cov | none => cov.insert f
    for (path, nested?) in entries do
      match path with
      | [f] =>
        if let some nf := nested? then
          let some ft ← projectFieldType sName dummy f | return true
          if ← hasMissingStructFields ft (extractStructFieldEntries nf) then return true
        covered := markField covered f
      | f :: rest => dotted := dotted.insert f ((dotted.getD f #[]).push (rest, nested?))
      | [] => return true
    for (f, sub) in dotted.toArray do
      let some ft ← projectFieldType sName dummy f | return true
      if ← hasMissingStructFields ft sub then return true
      covered := markField covered f
    return (getStructureFieldsFlattened env sName (includeSubobjectFields := false)).any (!covered.contains ·)

mutual
private partial def collectTermBodyParts (rhs : Syntax) (acc : Array Syntax.Range) (tp : Bool) : Array Syntax.Range × Bool :=
  let t := unwrapParenTerm rhs
  if t.getKind == ``Lean.Parser.Term.byTactic then match t.getRange? (canonicalOnly := true) with | some r => (acc.push r, tp) | none => (acc, true)
  else if t.getKind == ``Lean.Parser.Term.structInst && t.getNumArgs >= 4 then
    let en := t.getArg 3
    collectStructInstFields (t.getArg 2) acc (tp || (t.getArg 1).getNumArgs > 0 || (en.getNumArgs > 0 && (en.getArg 0).getNumArgs > 0))
  else (acc, true)

private partial def collectStructInstFields (stx : Syntax) (acc : Array Syntax.Range) (tp : Bool) : Array Syntax.Range × Bool :=
  let k := stx.getKind
  if k == ``Lean.Parser.Term.structInstField then
    let (h, a, t) := if stx.getNumArgs > 1 then (stx.getArg 1).getArgs.foldl (init := (false, acc, tp)) fun (h, a, t) arg =>
      if arg.getKind == ``Lean.Parser.Term.structInstFieldDef && arg.getNumArgs > 0 then
        let (a', t') := collectTermBodyParts (arg.getArg (arg.getNumArgs - 1)) a t; (true, a', t')
      else if arg.getKind == ``Lean.Parser.Term.structInstFieldEqns then
        let (a', t', _) := collectMatchAltParts arg a t #[]; (true, a', t')
      else (h, a, t) else (false, acc, tp)
    if h then (a, t) else (a, true)
  else if k == ``Lean.Parser.Term.structInstFields || k == `null then stx.getArgs.foldl (init := (acc, tp)) fun (a, t) arg => collectStructInstFields arg a t
  else if !stx.isAtom then (acc, true) else (acc, tp)

private partial def collectMatchAltParts (stx : Syntax) (acc : Array Syntax.Range) (tp : Bool) (sr : Array Syntax)
    : Array Syntax.Range × Bool × Array Syntax :=
  let k := stx.getKind
  if k == ``Lean.Parser.Term.matchAlt then
    if stx.getNumArgs > 0 then
      let rhs := unwrapParenTerm (stx.getArg (stx.getNumArgs - 1))
      let (a', tp') := collectTermBodyParts rhs acc tp
      (a', tp', match structInstArg? rhs with | some s => sr.push s | none => sr)
    else (acc, true, sr)
  else if k == ``Lean.Parser.Term.match || k == ``Lean.Parser.Term.byTactic then (acc, tp, sr)
  else stx.getArgs.foldl (init := (acc, tp, sr)) fun (a, t, s) arg => collectMatchAltParts arg a t s
end

private partial def collectBodySpans (targetRange : Syntax.Range)
    (acc : Array Syntax.Range × Array Syntax.Range × Array Syntax.Range × Bool × Array Syntax) (stx : Syntax)
    : Array Syntax.Range × Array Syntax.Range × Array Syntax.Range × Bool × Array Syntax :=
  let k := stx.getKind
  if k == ``Lean.Parser.Term.whereDecls then acc else
    let (b, t, e, tp, sr) := acc
    let acc' := match stx.getRange? (canonicalOnly := true) with
      | some r =>
        if !rangeContained targetRange r then acc
        else if k == ``Lean.Parser.Command.declValSimple then
          let (e', tp', sr') := if stx.getNumArgs > 1 then
            let rhs := unwrapParenTerm (stx.getArg 1)
            if rhs.getKind == ``Lean.Parser.Term.byTactic || (structInstArg? rhs).isSome then
              let (e1, tp1) := collectTermBodyParts rhs e tp; (e1, tp1, match structInstArg? rhs with | some s => sr.push s | none => sr)
            else (e, tp, sr) else (e, tp, sr)
          (b.push r, t, e', tp', sr')
        else if k == ``Lean.Parser.Command.declValEqns then let (e', tp', sr') := collectMatchAltParts stx e tp sr; (b.push r, t, e', tp', sr')
        else if k == ``Lean.Parser.Command.whereStructInst then
          let (e', tp', sr') := if stx.getNumArgs > 1 then
            let fs := stx.getArg 1; let (e1, tp1) := collectStructInstFields fs e tp; (e1, tp1, sr.push fs) else (e, tp, sr)
          (b.push r, t, e', tp', sr')
        else if k == ``Lean.Parser.Termination.decreasingBy then (b, t.push r, e, tp, sr) else acc
      | none => acc
    stx.getArgs.foldl (collectBodySpans targetRange) acc'

private def isIdentChar (c : Char) : Bool := c.isAlphanum || c == '_' || c == '\'' || c == '.'
private def containsNameWord (haystack needle : String) : Bool :=
  !needle.isEmpty &&
    let rec go (prev : Bool) : List Char → Bool
      | [] => false
      | cs@(c :: rest) =>
        if !prev && cs.take needle.length == needle.toList then
          match cs.drop needle.length with | [] => true | nxt :: _ => !isIdentChar nxt || go (isIdentChar c) rest
        else go (isIdentChar c) rest
    go false haystack.toList

private partial def findMutualRange (targetRange : Syntax.Range) (stx : Syntax) : Option Syntax.Range :=
  (if stx.getKind == ``Lean.Parser.Command.mutual then stx.getRange? (canonicalOnly := true) |>.filter (rangeContained · targetRange) else none)
  <|> stx.getArgs.findSome? (findMutualRange targetRange)

private abbrev RawRoot := MVarId × String × ContextInfo × MetavarContext × MetavarContext
private structure RawEvent where
  ti : TacticInfo
  ctx : ContextInfo
  range : Syntax.Range
  names : Array Name
  children : Array RawEvent
  rootMCtxAfter : MetavarContext

private def normalizeSpace (s : String) : String :=
  " ".intercalate (s.split Char.isWhitespace |>.toList.map (·.toString) |>.filter (!·.isEmpty))
private def sliceInput (input : String) (sPos ePos : String.Pos.Raw) : String :=
  if sPos.byteIdx ≤ ePos.byteIdx && ePos.byteIdx ≤ input.utf8ByteSize then String.Pos.Raw.extract input sPos ePos else ""

private def elideStepText (input : String) (fileMap : FileMap) (range : Syntax.Range) (children : Array RawEvent) : String :=
  let full := sliceInput input range.start range.stop
  if (fileMap.toPosition range.start).line == (fileMap.toPosition range.stop).line then normalizeSpace full
  else match children.foldl (init := none) fun acc ch =>
      if ch.range.start.byteIdx > range.start.byteIdx then
        some (match acc with | none => ch.range.start | some p => if ch.range.start.byteIdx < p.byteIdx then ch.range.start else p)
      else acc with
    | some cStart =>
      let fallback := normalizeSpace (full.splitOn "\n" |>.headD full)
      match (sliceInput input range.start cStart).splitOn "\n" |>.map (·.trimAscii.toString) |>.filter (!·.isEmpty) with
      | [] => fallback
      | first :: _ =>
        let clean := if first.endsWith "|" || first.endsWith "·" then first.dropEnd 1 |>.trimAscii.toString else first
        if clean.isEmpty then fallback else normalizeSpace clean
    | none => normalizeSpace full

private def isAssignedOrDelayed (mctx : MetavarContext) (m : MVarId) : Bool := mctx.eAssignment.contains m || mctx.dAssignment.contains m
private abbrev ReachState := Std.HashSet Expr × Std.HashSet MVarId × Array MVarId

private partial def reachExpr (mctx : MetavarContext) (goalSet : Std.HashSet MVarId) (start : MVarId) (e : Expr) : StateM ReachState Unit :=
  walkExpr (fun cur => do
    if (← get).1.contains cur then return false
    modify fun (ve, vm, f) => (ve.insert cur, vm, f)
    match cur with
    | .mvar m =>
      if m == start || (← get).2.1.contains m then return false
      modify fun (ve, vm, f) => (ve, vm.insert m, f)
      if goalSet.contains m then modify fun (ve, vm, f) => (ve, vm, f.push m); return false
      if let some v := followMVar mctx m then reachExpr mctx goalSet start v
      return false
    | _ => return true) e

private partial def isEffectivelyOpen (mctx : MetavarContext) (seen : Std.HashSet MVarId) (m : MVarId) : Bool :=
  if seen.contains m then true else if mctx.eAssignment.contains m then false
  else match mctx.dAssignment.find? m with | some d => isEffectivelyOpen mctx (seen.insert m) d.mvarIdPending | none => true

private def runDirectScan (mctx : MetavarContext) (goalSet : Std.HashSet MVarId) (ms : Array MVarId) : ScanState :=
  (for m in ms do if let some v := followMVar mctx m then scanExpr (some (mctx, goalSet, m)) false v : StateM ScanState Unit).run {} |>.2

private def classifyGoalFinal (mctx : MetavarContext) (goalSet : Std.HashSet MVarId) (m : MVarId) : String × Option String :=
  if (mctx.findDecl? m).isNone then ("gone", none)
  else if isEffectivelyOpen mctx {} m then ("open", none)
  else let st := runDirectScan mctx goalSet #[m]; ("assigned", some (if st.hasSyn then "error" else if st.hasUser then "sorry" else "proof"))

private abbrev TreeWalkCtx := Name × Parser.SyntaxNodeKindSet × Array Syntax.Range × Array Syntax.Range × Array Syntax.Range × Std.HashMap Name (Array Name)

private partial def walkInfoTree (w : TreeWalkCtx) (ctx? : Option ContextInfo)
    (rootMCtx? : Option MetavarContext) (collectNames : Bool) (tree : InfoTree)
    : StateM (Array RawRoot) (Array RawEvent × Array Name) := do
  let (target, tacticKinds, exactBodyBySpans, termSpans, allAllowedSpans, localAliases) := w
  match tree with
  | .context pci sub => walkInfoTree w (pci.mergeIntoOuter? ctx?) rootMCtx? collectNames sub
  | .hole _ => return (#[], #[])
  | .node info children =>
    let walkChildren (rM : Option MetavarContext) (col : Bool) := children.foldlM (init := (#[], #[])) fun (evs, ns) ch => do
      let (es, cns) ← walkInfoTree w ctx? rM col ch; return (evs ++ es, if col then ns ++ cns else ns)
    match info with
    | .ofTacticInfo ti =>
      match ctx?, ti.stx.getRange? (canonicalOnly := true) with
      | some ctx, some range =>
        if ctx.parentDecl? == some target && allAllowedSpans.any (rangeContained · range) then
          let kind := ti.stx.getKind
          if rootMCtx?.isNone && (kind == ``Lean.Parser.Term.byTactic
              || (termSpans.any (rangeContained · range) && (kind == ``Lean.Parser.Termination.decreasingBy || tacticKinds.contains kind))) then
            let whereKind := if termSpans.any (rangeContained · range) then "termination"
              else if exactBodyBySpans.any (fun b => b.start == range.start && b.stop == range.stop) then "body" else "term"
            for g in ti.goalsBefore do modify (·.push (g, whereKind, ctx, ti.mctxBefore, ti.mctxAfter))
            let (evs, _) ← walkChildren (some ti.mctxAfter) false
            return (if tacticKinds.contains kind then #[{ ti, ctx, range, names := #[], children := evs, rootMCtxAfter := ti.mctxAfter }] else evs, #[])
          else if let some rMCtx := rootMCtx? then if tacticKinds.contains kind then
            let (cEvs, cNames) ← walkChildren rootMCtx? true
            return (#[{ ti, ctx, range, names := cNames, children := cEvs, rootMCtxAfter := rMCtx }], #[])
        walkChildren rootMCtx? collectNames
      | _, _ => walkChildren rootMCtx? collectNames
    | .ofTermInfo termInfo =>
      let mut names : Array Name := #[]
      if collectNames && (termInfo.stx.getRange? (canonicalOnly := true)).isSome then
        match termInfo.expr.getAppFn with
        | .const c _ => names := names.push c
        | .fvar fid => if let some ldecl := termInfo.lctx.find? fid then
          if ldecl.isAuxDecl then if let some mapped := localAliases.get? ldecl.userName.eraseMacroScopes then names := names ++ mapped
          if let some val := ldecl.value? then names := names ++ val.getUsedConstants
        | _ => pure ()
      let (evs, cNames) ← walkChildren rootMCtx? collectNames; return (evs, names ++ cNames)
    | _ => walkChildren rootMCtx? collectNames

private abbrev GoalRecord := MVarId × ContextInfo × MetavarContext × MetavarContext
private abbrev GoalCollector := Std.HashMap MVarId Nat × Array GoalRecord

private def registerGoal (mvar : MVarId) (ctx : ContextInfo) (mctx rootMCtxAfter : MetavarContext) : StateM GoalCollector Unit := do
  let (idMap, recs) ← get; if !idMap.contains mvar && (mctx.findDecl? mvar).isSome then
    set (idMap.insert mvar recs.size, recs.push (mvar, ctx, mctx, rootMCtxAfter))

private partial def collectEventGoals (ev : RawEvent) : StateM GoalCollector Unit := do
  for g in ev.ti.goalsBefore do registerGoal g ev.ctx ev.ti.mctxBefore ev.rootMCtxAfter
  for ch in ev.children do collectEventGoals ch
  for g in ev.ti.goalsAfter do registerGoal g ev.ctx ev.ti.mctxAfter ev.rootMCtxAfter

private def ppExprLine (e : Expr) : MetaM String := do
  try return normalizeSpace ((← PrettyPrinter.ppExpr (← instantiateMVars e)).pretty 1000) catch _ => return normalizeSpace (toString e)

private abbrev HypItem := String × String × Option String

private def ppGoalInfo (rec : GoalRecord) (goalSet : Std.HashSet MVarId)
    : IO (Option String × Array HypItem × String × String × Option String) := do
  let (mvar, ctx, mctx, rootMCtxAfter) := rec
  let (finalStr, closedBy?) := classifyGoalFinal rootMCtxAfter goalSet mvar
  let action : MetaM (Option String × Array HypItem × String) := do
    let some mdecl := (← getMCtx).findDecl? mvar | return (none, #[], "?")
    let tag? := if mdecl.userName.isAnonymous then none else some mdecl.userName.eraseMacroScopes.toString
    let lctx : LocalContext := Id.run <| mdecl.lctx.sanitizeNames.run' { options := (← getOptions) }
    Meta.withLCtx lctx mdecl.localInstances do
      let mut hs := #[]
      for ldecl in lctx do
        if ldecl.isAuxDecl || ldecl.isImplementationDetail then continue
        let hVal? ← match ldecl with
          | .ldecl _ _ _ _ val (nondep := false) .. =>
            let val ← instantiateMVars val
            let s ← if ← Meta.ppGoal.shouldShowLetValue mdecl.kind.isSyntheticOpaque val then ppExprLine val else pure "⋯"
            pure (some s)
          | _ => pure none
        hs := hs.push (ldecl.userName.simpMacroScopes.toString, ← ppExprLine ldecl.type, hVal?)
      return (tag?, hs, ← ppExprLine mdecl.type)
  let (tag?, hs, tgt) ← try pure ((← ctx.runCoreM (action.run {} { mctx })).1) catch _ => pure (none, #[], "?")
  return (tag?, hs, tgt, finalStr, closedBy?)

private partial def emitEvents (input : String) (fileMap : FileMap) (idByMVar : Std.HashMap MVarId Nat)
    (goalSet : Std.HashSet MVarId) (allGoalMVars : Array MVarId) (knownNames : NameSet) (ev : RawEvent)
    : StateM (Array Json) (Json × Std.HashSet MVarId) := do
  let stepId := (← get).size
  let (startPos, endPos) := (fileMap.toPosition ev.range.start, fileMap.toPosition ev.range.stop)
  let (beforeIds, afterIds) := (ev.ti.goalsBefore.toArray.filterMap idByMVar.get?, ev.ti.goalsAfter.toArray.filterMap idByMVar.get?)
  let mut assignedMVars := #[]; let mut assignedIds := #[]; let mut declaredIds := #[]
  for m in allGoalMVars do
    let gid := idByMVar.get! m
    if !isAssignedOrDelayed ev.ti.mctxBefore m && isAssignedOrDelayed ev.ti.mctxAfter m then assignedMVars := assignedMVars.push m; assignedIds := assignedIds.push gid
    if (ev.ti.mctxBefore.findDecl? m).isNone && (ev.ti.mctxAfter.findDecl? m).isSome then declaredIds := declaredIds.push gid
  let reachJson := assignedMVars.map fun m =>
    let (_, (_, _, reached)) := (match followMVar ev.ti.mctxAfter m with
      | some v => reachExpr ev.ti.mctxAfter goalSet m v | none => pure () : StateM ReachState Unit).run ({}, {}, #[])
    Json.arr #[toJson (idByMVar.get! m), toJson (reached.filterMap idByMVar.get?)]
  modify (·.push .null)
  let mut childJsons := #[]; let mut childAssigned : Std.HashSet MVarId := {}
  for ch in ev.children do
    let (cj, ca) ← emitEvents input fileMap idByMVar goalSet allGoalMVars knownNames ch
    childJsons := childJsons.push cj; for m in ca do childAssigned := childAssigned.insert m
  let ownAssigned := assignedMVars.filter (!childAssigned.contains ·)
  let mut nameSet := ev.names.foldl (·.insert ·) ({} : NameSet)
  if !ownAssigned.isEmpty then
    for c in (runDirectScan ev.ti.mctxAfter goalSet ownAssigned).consts.toArray do if knownNames.contains c then nameSet := nameSet.insert c
  let stepJson := Json.mkObj [kv "id" stepId, kv "kind" ev.ti.stx.getKind.toString, kv "text" (elideStepText input fileMap ev.range ev.children),
    kv "span" (spanJson startPos.line startPos.column endPos.line endPos.column), kv "names" (sortedNames nameSet)]
  modify (·.set! stepId stepJson)
  return (Json.mkObj [kv "step" stepId, kv "before" beforeIds, kv "after" afterIds, kv "assigned" assignedIds,
    kv "declared" declaredIds, kv "reach" (Json.arr reachJson), kv "children" (Json.arr childJsons)], assignedMVars.foldl (·.insert ·) childAssigned)

private def posLeq (a b : Position) : Bool := a.line < b.line || (a.line == b.line && a.column ≤ b.column)
private def posInDeclRange (r : DeclarationRange) (pos : Position) : Bool := posLeq r.pos pos && posLeq pos r.endPos
private def addAlias (m : Std.HashMap Name (Array Name)) (k v : Name) : Std.HashMap Name (Array Name) :=
  let prev := m.getD k #[]; if prev.contains v then m else m.insert k (prev.push v)

private def extractOneTarget (setup : ModuleSetup) (filePath src : String)
    (inputCtx : Parser.InputContext) (finalState : Elab.Frontend.State) (privateEnv : Environment)
    (tacticKinds : Parser.SyntaxNodeKindSet) (localDeclRanges : Array (Name × DeclarationRange × Bool))
    (fileMessages : Array (String × Position × String)) (targetQuery : String) : IO (Except String Json) := do
  let coreCtx : Core.Context := { fileName := filePath, fileMap := inputCtx.fileMap }
  let target ← match ← runCore coreCtx privateEnv (resolveTarget privateEnv targetQuery) with | .ok n => pure n | .error msg => return .error msg
  let some targetCi := privateEnv.checked.get.find? target <|> privateEnv.find? target | return .error s!"theorem '{target}' not found in environment"
  if targetCi.isUnsafe then return .error s!"'{target}' is an unsafe declaration and cannot be checked as a theorem"
  if !(targetCi matches .thmInfo _ | .axiomInfo _) then return .error s!"'{target}' is a {kindStr targetCi}, not a theorem"
  let modOf (n : Name) := match privateEnv.getModuleIdxFor? n with | some idx => privateEnv.header.moduleNames[idx.toNat]!.toString | none => setup.name.toString
  let inPackage (n : Name) := match privateEnv.getModuleIdxFor? n with
    | none => true
    | some idx => match setup.package? with | some pkg => setup.importArts.contains privateEnv.header.moduleNames[idx.toNat]! && privateEnv.getModulePackageByIdx? idx == some pkg | none => false
  let targetAxioms ← runCore coreCtx privateEnv (collectAxioms target)
  let targetRanges ← runCore coreCtx privateEnv (findDeclarationRanges? target)
  let targetByteRange? := targetRanges.map fun r => { start := inputCtx.fileMap.ofPosition r.range.pos, stop := inputCtx.fileMap.ofPosition r.range.endPos : Syntax.Range }
  let ownRange? := targetRanges.map (·.range)
  let mutualDeclRange? := (targetByteRange?.bind fun tr => finalState.commands.findSome? (findMutualRange tr)).map fun mr =>
    let (p, e) := (inputCtx.fileMap.toPosition mr.start, inputCtx.fileMap.toPosition mr.stop)
    { pos := p, endPos := e, charUtf16 := p.column, endCharUtf16 := e.column : DeclarationRange }
  let findOwner (pos : Position) := (localDeclRanges.find? fun (_, r, _) => posInDeclRange r pos).map (·.1)
  let mutualSibs : Array Name := match mutualDeclRange? with
    | some mr => localDeclRanges.foldl (init := #[]) fun acc (nm, r, isThm) => if isThm && posInDeclRange mr r.pos && posInDeclRange mr r.endPos && !acc.contains nm then acc.push nm else acc
    | none => #[]
  let mut work := #[target]; let mut seen : NameSet := ({} : NameSet).insert target; let mut knownNames : NameSet := {}
  let mut pending := #[]; let mut outsideJson := #[]; let mut idx := 0
  while idx < work.size do
    let n := work[idx]!; idx := idx + 1
    let some ci := privateEnv.checked.get.find? n <|> privateEnv.find? n | continue
    if inPackage n then
      knownNames := knownNames.insert n; let (usesSet, hits0) := scanConstant ci
      let (visible, isUserDef) ← runCore coreCtx privateEnv (classifyDecl privateEnv target n ci)
      for u in usesSet.toArray.qsort Name.lt do if !seen.contains u then seen := seen.insert u; work := work.push u
      pending := pending.push (n, ci, visible, isUserDef, usesSet, hits0)
    else
      let axs ← runCore coreCtx privateEnv (collectAxioms n)
      if (ci matches .thmInfo _) || !axs.isEmpty then
        knownNames := knownNames.insert n
        outsideJson := outsideJson.push <| .mkObj [kv "name" n.toString, kv "kind" (kindStr ci), kv "home" (modOf n), kv "axioms" (axs.qsort Name.lt |>.map Name.toString)]
  let declsJson ← pending.mapM fun (n, ci, visible, isUserDef, usesSet, sorries0) => do
    let ranges ← runCore coreCtx privateEnv (findDeclarationRanges? n)
    let docJson ← if visible then pure (opt ((← findDocString? privateEnv n (includeBuiltin := false)).map (·.trimAscii.toString))) else pure .null
    let stmt ← if visible then ppType privateEnv ci.type else pure ""
    let isCurrentMod := (privateEnv.getModuleIdxFor? n).isNone; let mut seenKeys : Std.HashSet String := {}; let mut sorriesJson := #[]
    for (syn, at?) in sorries0 do
      let key := match at? with | some (l, c) => s!"{syn}:{l}:{c}" | none => s!"{syn}:none"
      if !seenKeys.contains key then
        seenKeys := seenKeys.insert key
        let ownerJson := if isCurrentMod && !visible && !isUserDef then opt (at?.bind fun (l, c) => (findOwner ⟨l, c⟩).map fun o => (privateToUserName o).toString) else .null
        sorriesJson := sorriesJson.push <| .mkObj [kv "synthetic" syn, ("at", match at? with | some (l, c) => placeJson l c | none => .null), ("in", ownerJson)]
    let groupNames := if n == target then sortedNames (mutualSibs.foldl (·.insert ·) (ci.all.foldl (·.insert ·) ({} : NameSet))) else (ci.all.map Name.toString).toArray
    return .mkObj [kv "name" n.toString, kv "userName" (privateToUserName n).toString, kv "kind" (kindStr ci), kv "visible" visible, kv "isUserDef" isUserDef,
      kv "module" (modOf n), ("line", opt (ranges.map (·.selectionRange.pos.line))), ("doc", docJson), kv "statement" stmt,
      kv "group" groupNames, kv "uses" (sortedNames usesSet), kv "sorries" (Json.arr sorriesJson)]
  let mut localAliases : Std.HashMap Name (Array Name) := {}
  let targetUser := privateToUserName target; let targetPfx := targetUser.toString ++ "."
  let parentPfx := match targetUser with | .str p _ => if p.isAnonymous then "" else p.toString ++ "." | _ => ""
  let addPfx (pfx : String) (nm : Name) (m : Std.HashMap Name (Array Name)) :=
    let u := (privateToUserName nm).toString; if !pfx.isEmpty && u.startsWith pfx then addAlias m (Name.mkSimple (u.drop pfx.length).toString) nm else m
  for (n, _) in pending do
    localAliases := addPfx targetPfx n localAliases
    if !(privateToUserName n).toString.startsWith targetPfx then localAliases := addPfx parentPfx n localAliases
  for nm in (mutualSibs.push target) do if let .str _ leaf := privateToUserName nm then localAliases := addAlias localAliases (Name.mkSimple leaf) nm
  for (nm, _, isThm) in localDeclRanges do if isThm then localAliases := addPfx parentPfx nm localAliases
  for (nm, _, isThm) in localDeclRanges do if isThm then if let .str _ leaf := privateToUserName nm then
    let k := Name.mkSimple leaf; if (localAliases.getD k #[]).isEmpty then localAliases := localAliases.insert k #[nm]
  let (bodySpans, termSpans, exactBodyBySpans, hasTermBodyPart, structRoots) := match targetByteRange? with
    | some tr => finalState.commands.foldl (collectBodySpans tr) (#[], #[], #[], false, #[]) | none => (#[], #[], #[], false, #[])
  let missingStructField ← structRoots.anyM fun fs => do
    try runCore coreCtx privateEnv ((hasMissingStructFields targetCi.type (extractStructFieldEntries fs)).run' {} {}) catch _ => pure false
  let allAllowedSpans := let c := bodySpans ++ termSpans; if c.isEmpty then (match targetByteRange? with | some tr => #[tr] | none => #[]) else c
  let walkCtx : TreeWalkCtx := (target, tacticKinds, exactBodyBySpans, termSpans, allAllowedSpans, localAliases)
  let (topEvents, roots) := (finalState.commandState.infoState.trees.foldlM (init := #[]) fun evs t =>
    return evs ++ (← walkInfoTree walkCtx none none false t).1).run #[]
  let scriptJson ← if roots.isEmpty then pure .null else do
    let (_, (idByMVar, records)) := (do for (g, _, ctx, mb, ma) in roots do registerGoal g ctx mb ma; for ev in topEvents do collectEventGoals ev).run ({}, #[])
    let allGoalMVars := records.map (·.1); let goalSet := allGoalMVars.foldl (·.insert ·) ({} : Std.HashSet MVarId)
    let mut hypMap : Std.HashMap HypItem Nat := {}; let mut hypsJson := #[]; let mut goalsJson := #[]
    for (rec, gid) in records.zipIdx do
      let (tag?, hs, tgt, finalStr, closedBy?) ← ppGoalInfo rec goalSet; let mut hIds := #[]
      for h@(hn, ht, hv) in hs do match hypMap.get? h with
        | some hid => hIds := hIds.push hid
        | none => let hid := hypsJson.size; hypMap := hypMap.insert h hid; hIds := hIds.push hid; hypsJson := hypsJson.push <| .mkObj [kv "name" hn, kv "type" ht, ("value", opt hv)]
      goalsJson := goalsJson.push <| .mkObj [kv "id" gid, ("tag", opt tag?), kv "hyps" hIds, kv "target" tgt, kv "final" finalStr, ("closedBy", opt closedBy?)]
    let mut rootsJson := #[]; let mut seenRoots : Std.HashSet Nat := {}; let mut bodyRootCount := 0; let mut hasTermRoot := false
    for (g, wk, _) in roots do if let some gid := idByMVar.get? g then if !seenRoots.contains gid then
      seenRoots := seenRoots.insert gid; if wk == "body" then bodyRootCount := bodyRootCount + 1 else if wk == "term" then hasTermRoot := true
      rootsJson := rootsJson.push <| .mkObj [kv "goal" gid, kv "where" wk]
    let (eventsJson, stepsArr) := (topEvents.mapM fun ev => return (← emitEvents src inputCtx.fileMap idByMVar goalSet allGoalMVars knownNames ev).1).run #[]
    let bodyText := match bodySpans[0]? <|> targetByteRange? with | some b => sliceInput src b.start b.stop | none => ""
    pure <| .mkObj [kv "bodyText" bodyText, kv "roots" (Json.arr rootsJson), kv "goals" (Json.arr goalsJson),
      kv "hyps" (Json.arr hypsJson), kv "steps" (Json.arr stepsArr), kv "events" (Json.arr eventsJson),
      kv "partial" (hasTermRoot || hasTermBodyPart || missingStructField || (bodyRootCount == 0))]
  let targetHasSorryAx := targetAxioms.contains ``sorryAx
  let (targetUserName, targetShortName) := ((privateToUserName target).toString, ((privateToUserName target).updatePrefix .anonymous).toString)
  let mut effectiveRange? := ownRange?; let mut msgsJson := #[]
  for (sev, pos, txt) in fileMessages do
    let inOwn := match ownRange? with | some r => posInDeclRange r pos | none => true
    let inMutualErr := !inOwn && sev == "error" && targetHasSorryAx && match mutualDeclRange? with
      | some mr => posInDeclRange mr pos && ((findOwner pos).isNone || containsNameWord txt targetUserName || containsNameWord txt targetShortName) | none => false
    if inOwn || inMutualErr then
      msgsJson := msgsJson.push <| .mkObj [kv "severity" sev, kv "at" (placeJson pos.line pos.column), kv "text" txt]
      if inMutualErr then
        let pt : DeclarationRange := { pos, endPos := pos, charUtf16 := pos.column, endCharUtf16 := pos.column }
        effectiveRange? := some (match effectiveRange? with
          | some r => { pos := if posLeq r.pos pt.pos then r.pos else pt.pos, endPos := if posLeq pt.endPos r.endPos then r.endPos else pt.endPos, charUtf16 := r.charUtf16, endCharUtf16 := r.endCharUtf16 }
          | none => pt)
  let spanObj := match effectiveRange? with | some r => spanJson r.pos.line r.pos.column r.endPos.line r.endPos.column | none => spanJson 1 0 1 0
  return .ok <| .mkObj [
    kv "format" (1 : Nat), kv "lean" s!"v{Lean.versionString}", kv "file" filePath, kv "module" setup.name.toString,
    ("package", opt setup.package?), kv "target" target.toString, kv "targetSpan" spanObj,
    kv "axioms" (targetAxioms.qsort Name.lt |>.map Name.toString), kv "decls" (Json.arr declsJson),
    kv "outside" (Json.arr outsideJson), ("script", scriptJson), kv "messages" (Json.arr msgsJson)]

private unsafe def runExtract (setupPath outPath filePath : String) (targetQueries : Array String) : IO UInt32 := do
  initSearchPath (← getBuildDir); enableInitializersExecution
  let setup ← ModuleSetup.load setupPath; for dynlib in setup.dynlibs do Lean.loadDynlib dynlib
  let input ← IO.FS.readFile filePath; let inputCtx := Parser.mkInputContext input filePath
  let (header, parserState, messages) ← Parser.parseHeader inputCtx
  if setup.isModule || HeaderSyntax.isModule header then IO.eprintln s!"statechart: Lean module-header files are not supported in v1 ({filePath})"; return 2
  let opts := Elab.async.set setup.options.toOptions false
  let (env, messages) ← Elab.processHeaderCore (HeaderSyntax.startPos header) (setup.imports?.getD (HeaderSyntax.imports header))
    false opts messages inputCtx (plugins := setup.plugins) (mainModule := setup.name) (package? := setup.package?) (arts := setup.importArts) (headerStx? := some header)
  let finalState ← Elab.IO.processCommands inputCtx parserState { Command.mkState env messages opts with infoState.enabled := true }
  let privateEnv := finalState.commandState.env.setExporting false
  let coreCtx : Core.Context := { fileName := filePath, fileMap := inputCtx.fileMap }
  let tacticKinds : Parser.SyntaxNodeKindSet := ((Parser.parserExtension.getState privateEnv).categories.find? `tactic).map (·.kinds) |>.getD {}
  let mut rawRanges : Array (Name × DeclarationRange × Bool × Nat) := #[]
  for (n, ci) in privateEnv.constants.foldStage2 (fun acc n ci => acc.push (n, ci)) #[] do
    let (isThm, isDef) := (ci matches .thmInfo _, ci matches .defnInfo _)
    if isThm || isDef then if let some r ← runCore coreCtx privateEnv (findDeclarationRanges? n) then
      if !(← runCore coreCtx privateEnv (isCompilerGeneratedThm privateEnv n)) then
        let (sB, eB) := ((inputCtx.fileMap.ofPosition r.range.pos).byteIdx, (inputCtx.fileMap.ofPosition r.range.endPos).byteIdx)
        rawRanges := rawRanges.push (n, r.range, isThm, if eB >= sB then eB - sB else 0)
  let localDeclRanges := (rawRanges.qsort fun a b => if a.2.2.2 != b.2.2.2 then a.2.2.2 < b.2.2.2 else Name.lt a.1 b.1).map fun (n, r, isThm, _) => (n, r, isThm)
  let fileMessages ← finalState.commandState.messages.toList.foldlM (init := #[]) fun acc msg =>
    if msg.fileName == filePath && (msg.severity == .error || msg.severity == .warning) then
      return acc.push (if msg.severity == .error then "error" else "warning", msg.pos, (← msg.data.toString).trimAscii.toString)
    else return acc
  let mut outLines := #[]
  for query in targetQueries do
    match ← extractOneTarget setup filePath inputCtx.fileMap.source inputCtx finalState privateEnv tacticKinds localDeclRanges fileMessages query with
    | .ok factsJson => outLines := outLines.push factsJson.compress | .error msg => IO.eprintln s!"statechart: {msg}"; return 2
  IO.FS.writeFile outPath ("\n".intercalate outLines.toList ++ "\n"); return 0

def main (args : List String) : IO UInt32 := do
  match args with
  | setupPath :: outPath :: filePath :: targets@(_ :: _) => unsafe runExtract setupPath outPath filePath targets.toArray
  | _ => IO.eprintln "usage: lean --run Extract.lean <setup.json> <out.ndjson> <file.lean> <theorem>..."; return 2
