; Example repo-local rules for specific Python frameworks: copy this file to
; `.tree-police/` in a repo that uses them. They used to ship as built-in
; rules, but they encode one org's conventions (a `*_workflow` naming scheme,
; pydantic's `@validate`, OCCT 7.8) and fired on ordinary code elsewhere.
;
; Check them against their fixtures:
;   tree-police --test --rules-dir examples/tree-police

; ============================================================
; category: temporal (severity "warning")
; ============================================================

; A decorated function that talks to Temporal but isn't an activity or a
; workflow: none of its decorators is `@activity.…` or `@workflow.…` (the
; temporalio SDK's `@activity.defn`, `@workflow.defn`, `@workflow.run`, …).
; Same whole-text trick as missing_route_validation below; "temporal" in the
; body is a heuristic, so expect the odd false positive.
((decorated_definition
  definition: (function_definition
    body: (block) @_body (#match? @_body "temporal"))) @missing_temporal_decorator
  (#not-match? @missing_temporal_decorator "@(activity|workflow)\\.")
  (#set! severity "warning")
  (#set! category "temporal")
  (#set! description "Temporal function missing an @activity/@workflow decorator"))

; await call directly in a *_workflow function's top-level body (does not
; descend into nested try/if/for blocks).
;
; The `[ ... ]` alternation exists because grammar builds differ: the
; `tree-sitter-python` crate (tree-police's embedded grammar) wraps a bare
; `await foo()` statement in `expression_statement`; the grammar behind the
; `tree-sitter query` CLI does not.
(function_definition
  name: (identifier) @_func_name
  body: (block
    [
      (expression_statement (await (call) @_call))
      (await (call) @_call)
    ]
  )
  (#match? @_func_name ".*_workflow$")
  (#set! severity "warning")
  (#set! category "temporal")
  (#set! description "Unhandled await in workflow (wrap in try/except)")
) @unhandled_await_in_workflow

; ============================================================
; category: web
; ============================================================

; Flask route handler missing a pydantic @validate(...) decorator.
;
; "This decorator is absent" can't be expressed structurally (no negation
; over sibling nodes), so this captures the whole decorated_definition and
; `#not-match?`es its text for "@validate(". The outer parens are
; load-bearing: a predicate can only name a capture declared before it, and
; a node's capture is declared at its closing paren (see AGENTS.md).
;
; Caveat: the text includes the function body, so "@validate(" in a comment
; or string there is a false negative, and decorator order isn't checked.
((decorated_definition
  (decorator
    (call
      function: (attribute
        attribute: (identifier) @_route_attr (#eq? @_route_attr "route")
      )
    )
  )
) @missing_route_validation
(#not-match? @missing_route_validation "@validate\\(")
(#set! severity "error")
(#set! category "web")
(#set! description "Flask route handlers must have @validate(...) directly after the route decorator"))

; ============================================================
; category: occt (OpenCASCADE via OCP / pythonocc)
; ============================================================

; OCCT 7.8 removed TopoDS_Shape::HashCode (and the other HashCode(upper)
; members); calls raise AttributeError at runtime. hash(shape) is the
; IsSame-consistent replacement in OCP.
((call function: (attribute attribute: (identifier) @_method) @occt_hashcode_call)
  (#eq? @_method "HashCode")
  (#set! severity "error")
  (#set! category "occt")
  (#set! description "HashCode() was removed in OCCT 7.8; use hash(shape)"))
