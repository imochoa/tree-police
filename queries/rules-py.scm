; Python rules, grouped by `category` rather than by file (see
; queries/README.md). Conventions:
;   - The one capture without a leading `_` is the rule ID (reported).
;   - Helper captures used only in predicates are prefixed with `_`.
;   - Severity is declared per pattern: (#set! severity "error|warning|log").
;     Omitting it defaults to "warning".

; ============================================================
; category: forbidden
; ============================================================

; Direct print() usage (enforce logger instead)
(call
  function: (identifier) @_func (#eq? @_func "print")
  (#set! severity "warning")
  (#set! category "forbidden")
  (#set! description "Use the logger instead of print()")
) @forbidden_print

; TODO/FIXME without a ticket reference. Whole words only: "autodoc" is not
; a TODO.
((comment) @todo
  (#match? @todo "(?i)\\b(TODO|FIXME)\\b")
  (#not-match? @todo "#[0-9]+")
  (#set! severity "log")
  (#set! category "forbidden")
  (#set! description "TODO/FIXME without a ticket reference (e.g. #123)"))

; subprocess.run/call/check_output/check_call without a timeout argument
(call
  function: (attribute
    object: (identifier) @_mod (#eq? @_mod "subprocess")
    attribute: (identifier) @_method (#match? @_method "^(run|call|check_output|check_call)$")
  )
  arguments: (argument_list) @_args
  (#not-match? @_args "timeout")
  (#set! severity "warning")
  (#set! category "forbidden")
  (#set! description "subprocess call without a timeout")
) @subprocess_no_timeout

; Bare except: clause (swallows everything, including KeyboardInterrupt).
; The `.` anchor makes the block the clause's first named child, so
; `except ValueError:` (whose first child is the exception type) is left alone.
((except_clause . (block)) @bare_except
  (#set! severity "warning")
  (#set! category "forbidden")
  (#set! description "Bare except swallows all exceptions"))

; os.system usage (invokes a shell; prefer subprocess)
(call
  function: (attribute
    object: (identifier) @_mod (#eq? @_mod "os")
    attribute: (identifier) @_func (#eq? @_func "system")
  )
  (#set! severity "error")
  (#set! category "forbidden")
  (#set! description "os.system() invokes a shell; prefer subprocess")
) @os_system_usage

; Nested list comprehensions are hard to understand
(list_comprehension
  (list_comprehension)
  (#set! severity "warning")
  (#set! category "forbidden")
)@nested_listcomp

; Calls with more than three positional arguments. Matched structurally:
; `(expression)` excludes keyword arguments and `*`/`**` splats, and nested
; calls/literals are single children (an earlier regex over the argument text
; split on every comma, so `np.array([1, 2, 3, 4])` counted as four arguments
; and `f(a, b, c, d, key=1)` as none).
(call
  arguments: (argument_list (expression) (expression) (expression) (expression))
  ; A style rule: `os.path.join(a, b, c, d)` is correct code, so it must not
  ; block a commit under the hook's `--fail-on error`.
  (#set! severity "warning")
  (#set! category "forbidden")
  (#set! description "Too many positional arguments")
) @too_many_posargs

; ============================================================
; category: security (all severity "error")
; ============================================================

; Hardcoded credentials or API keys
(assignment
  left: (identifier) @_var_name
  right: (string) @_value
  (#match? @_var_name "(?i)password|secret|token|api_key|apikey|api_secret|credential")
  (#match? @_value ".{8,}")
  (#set! severity "error")
  (#set! category "security")
  (#set! description "Possible hardcoded credential")
) @hardcoded_credential

; SQL query built by string concatenation (SQL injection risk). The string
; must read like a statement (two keywords, whole words): one keyword alone
; also matches prose such as "Updated: " or "Please select ", and this rule
; blocks commits.
(assignment
  right: (binary_operator
    left: (string) @_sql_string
    operator: "+"
    (#match? @_sql_string "(?is)\\b(SELECT\\b.+\\bFROM|INSERT\\s+INTO|UPDATE\\b.+\\bSET|DELETE\\s+FROM|(CREATE|DROP|ALTER)\\s+TABLE)\\b")
  )
  (#set! severity "error")
  (#set! category "security")
  (#set! description "SQL built by string concatenation (injection risk)")
) @sql_concat

; pickle.loads usage (arbitrary code execution risk)
(call
  function: (attribute
    object: (identifier) @_mod (#eq? @_mod "pickle")
    attribute: (identifier) @_func (#eq? @_func "loads")
  )
  (#set! severity "error")
  (#set! category "security")
  (#set! description "pickle.loads can execute arbitrary code")
) @pickle_loads_usage

; eval() or exec() usage
(call
  function: (identifier) @_func
  (#match? @_func "^(eval|exec)$")
  (#set! severity "error")
  (#set! category "security")
  (#set! description "eval()/exec() executes arbitrary code")
) @eval_exec_usage

; os.popen usage (shell injection risk)
(call
  function: (attribute
    object: (identifier) @_mod (#eq? @_mod "os")
    attribute: (identifier) @_func (#eq? @_func "popen")
  )
  (#set! severity "error")
  (#set! category "security")
  (#set! description "os.popen invokes a shell (injection risk)")
) @os_popen_usage

; ============================================================
; category: web
; ============================================================

; A small illustrative set of Python style rules, not an exhaustive policy.
; Framework rules (Temporal, Flask, OCCT) live in examples/tree-police/ as
; opt-in repo-local rules.

; Use an f-string instead of str.format().
(call
  function: (attribute
    attribute: (identifier) @_attr (#eq? @_attr "format")
  )
  (#set! severity "warning")
  (#set! category "web")
  (#set! description "Use an f-string instead of .format()")
) @str_format_call

; Nested ternary (conditional_expression inside another conditional_expression)
; -- both the explicitly-parenthesized form and the unparenthesized chained
; form (`a if b else c if d else e`, which the grammar nests in the `else`
; branch the same way) are covered. Use an explicit if/else instead.
(conditional_expression
  [
    (conditional_expression)
    (parenthesized_expression (conditional_expression))
  ]
  (#set! severity "warning")
  (#set! category "web")
  (#set! description "Avoid nested ternary operators; use an explicit if/else")
) @nested_ternary
