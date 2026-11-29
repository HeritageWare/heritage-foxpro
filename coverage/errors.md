# Visual FoxPro 9.0 SP2 errors

Open **Help → Coverage → Errors** to search the public numerical index by number or title. **Mapped** identifies a specific condition wired into the PRG runtime. **Reference only** identifies an indexed number that can be raised explicitly. Each entry opens its VFPX Help topic. [Error Messages Listed Numerically](https://www.vfphelp.com/vfp9/_5wn12q0uf.htm)

In the **Command Window**, try the following commands individually.

| Command | Visible result |
| --- | --- |
| `? 1 / 0` | A diagnostic with VFP error 1307 and a link to its Help topic |
| `ERROR 1307` | An explicit error with the message from the numerical index |
| `ERROR 'Check the account number.'` | Error 1098 with the supplied message |
| `? ERROR()` | Zero outside a handler and the current error number during a handler |

**Run** retains output written before an error and reports the source file and physical line. The CLI retains exit status 1 for failed execution and writes the number and reference to standard error when available. [ERROR command](https://www.vfphelp.com/vfp9/_5wn12pdm1.htm) · [ERROR() function](https://www.vfphelp.com/vfp9/_5wn12pqg9.htm)

## Runtime contract

`prg::Error` carries a kind, a physical source line, a detail message and, in the project host, the workspace-relative program name. The `VisualFoxPro` kind carries a number. The `Heritage` and `Host` kinds carry their original details. Error sites attach numbers directly. The IDE serializes this information as `diagnostic` with `kind`, `line`, `message`, optional `program` and `code`, and an optional `reference` with the index title and Help URL.

| Number | Implemented condition |
| --- | --- |
| 4 | Forward `SKIP` from EOF |
| 5 | Physical record number outside the open table in `GO n` |
| 9 | Incompatible operand types in a binary operation |
| 12 | Unresolved memory variable |
| 13 | Unresolved work-area alias |
| 38 | Backward `SKIP` from BOF |
| 52 | `GO` or `SKIP` with no open table |
| 1098 | Explicit character message via `ERROR` |
| 1307 | Numeric division by zero |
| 2059 | A structured exception reaching a procedural or system handler |
| 2071 | `THROW` with a value or without a current exception |

## Handlers in PRG programs

`ON ERROR` supports `DO ... WITH` for a same-source procedure or a scoped external PRG, an output command, an assignment, a form member call, or `RETRY`. Bare `ON ERROR` restores default handling. On completion of a procedural handler, execution continues after the failed statement. `RETRY` repeats an ordinary failed statement within the existing step budget. `ERROR()` and `MESSAGE()` expose the handler's error, while `MESSAGE(1)` retrieves the physical source line when available. `LINENO([1])` and `PROGRAM()` expose line and same-source procedure information in this profile. Top-level unnamed source has no program name. Inline handlers can persist between Command Window submissions. Named procedures are resolved in the source that registered the handler. [ON ERROR](https://www.vfphelp.com/vfp9/_5wn12pe3e.htm) · [RETRY](https://www.vfphelp.com/vfp9/_5wn12pekd.htm) · [MESSAGE()](https://www.vfphelp.com/vfp9/_5wn12prk3.htm) · [LINENO()](https://www.vfphelp.com/vfp9/_5wn12preh.htm) · [PROGRAM()](https://www.vfphelp.com/vfp9/_5wn12prwf.htm)

```foxpro
ON ERROR ? ERROR(), MESSAGE()
TRY
    ERROR 12, "account"
CATCH TO problem WHEN problem.ErrorNo = 12
    ? problem.ErrorNo, problem.Message
FINALLY
    ? "Cleanup"
ENDTRY
ON ERROR
```

A protected `TRY` body takes precedence over `ON ERROR`. The first matching `CATCH` runs and `FINALLY` executes during normal exit and unwinding. Nested catches can preserve the original exception with bare `THROW`, or pass a user value in a new exception with `THROW expression`. The exception record provides read-only `ErrorNo`, `Message`, `LineNo`, `Procedure`, `LineContents`, `StackLevel`, `Details` and `UserValue`. A structured exception keeps its original number while searching for a catch and is reported as 2059 if it reaches the procedural or system boundary. Unnumbered Heritage and host diagnostics remain terminal and still unwind through cleanup within engine limits. [TRY...CATCH...FINALLY](https://www.vfphelp.com/vfp9/_5wn12pfte.htm) · [Handler priority](https://www.vfphelp.com/vfp9/_5wn12p8fn.htm) · [Exception properties](https://www.vfphelp.com/vfp9/_5wn12pg7c.htm)

Numeric `ERROR` accepts a documented integer. The optional message parameter currently supports the documented substitution example for error 12. The implementation preserves prior output. Evidence is documentation, synthetic automated tests, and an adapted run of the structured control flow from a local sample. Original-runtime comparison of exact message text, procedure context, and dispatch remains pending. [ERROR command](https://www.vfphelp.com/vfp9/_5wn12pdm1.htm)

## External PRG calls

The project host loads scoped PRGs into the current runtime. An installed `ON ERROR` handler applies in called PRGs, and a handler installed or cleared by a called PRG applies after its return. The handler receives the faulting program and physical line and can retry an ordinary failed statement in that program. A `TRY` enclosing `DO` takes priority. External `DO ... WITH` binds scalar and bare-variable arguments to leading `PARAMETERS` or `LPARAMETERS` declarations. Recursion, total source byte, invocation and execution limits apply. [DO](https://www.vfphelp.com/vfp9/_5wn12pdii.htm) · [ON ERROR](https://www.vfphelp.com/vfp9/_5wn12pe3e.htm)

## Form Error event

Supported methods, including form and control `Init`, button `Click` and explicit `InteractiveChange` dispatch, can raise a numbered runtime error. A local `TRY` gets the first opportunity to catch it. The form engine then resolves executable `Error` code on the originating object or its class chain and supplies the error number, method name, and method-relative line. An explicit `THIS.Parent.Error(...)` call can transfer the error to its container. A container handler is otherwise independent of its child objects. A failing `Error` event terminates the action and restores the rendered control and list state. [Error Event](https://www.vfphelp.com/vfp9/_5wn12pop9.htm) · [Class and Object Error Handling](https://www.vfphelp.com/vfp9/_5wn12p8f3.htm)

Form events use the PRG executor with live object receivers and the shared data cursor. Dispatch ends the faulting method after its `Error` event. Complete object-handler continuation semantics and numbered failures for additional object and binding operations are pending. Evidence includes synthetic CLI and loopback integration tests and a sample-derived explicit parent forwarding probe. Original-runtime validation is pending.

## Procedural handling in interactive forms

A project launched through `DO FORM` carries the `ON ERROR` registration into the form session, including a registration made by an external startup PRG. The handler runs with its declaring PRG's routine names and scoped file resolution. It receives the event name and method-relative source information via `PROGRAM()`, `LINENO()`, and `MESSAGE(1)`. A handler can call an external PRG, update supported captions, emit text to the form's program output area, and resume or retry an ordinary failed statement. Implicit private startup variables remain available to the event and handler, including updates passed by reference. Closing or replacing the form releases this state. A directly opened SCX starts with its own handler state. [ON ERROR](https://www.vfphelp.com/vfp9/_5wn12pe3e.htm) · [Handler priority](https://www.vfphelp.com/vfp9/_5wn12p8fn.htm)

The event's `TRY` and the object's `Error` code keep their existing priority. With neither available, the session's procedural handler can handle the error. Replacing or clearing `ON ERROR` in a method affects later actions in that session. A project event loop shares the handler and implicit private variables among active forms. Method frames and read-only scoped project table access share the workspace data session. Private form data sessions remain pending. Evidence is documentation and synthetic project-to-form loopback integration. Original-runtime verification is pending.

## Project event loop

Run a project whose Main opens forms with `DO FORM` and then calls `READ EVENTS`. The IDE opens the form group and the PRG waits without losing its call frames. A form can run `CLEAR EVENTS`, or the user can select **Clear Events** in the IDE. Execution resumes at the following statement. Output and a terminal diagnostic remain visible in the IDE. A form can close independently through `THISFORM.Release` or its macOS close button. Closing all forms leaves `READ EVENTS` active until the user clears it or cancels the run. Nested `READ EVENTS` from a method runs as a no-op while a loop is active. [READ EVENTS](https://www.vfphelp.com/vfp9/_5wn12pecc.htm) · [CLEAR Commands](https://www.vfphelp.com/vfp9/_5wn12pcwd.htm)

The project can open up to 16 concurrent modeless forms. A supported event method can request `DO FORM`. The requested form initializes after that method finishes and appears in the IDE's form list. A PRG can also queue additional forms between event loops. `CLEAR EVENTS` stops dispatch and preserves the existing instances for the next `READ EVENTS`. Each form retains its address, caption, controls and output across cycles. The workspace data session retains work-area cursors, and the procedural handler and visible private variables synchronize with the resumed PRG. Completing the project run ends its interactive session. Modal activation, synchronous `DO FORM` initialization inside an event method, and private form data sessions remain pending. The noninteractive CLI retains its existing project execution path. Evidence is documentation, synthetic loopback integration and the browser workflow. Original-runtime verification remains pending.

## Remaining error-handling work

1. Extend the handler commands and validate scope, message text, and continuation against Visual FoxPro.
2. Complete message parameter handling, procedure and line metadata, filter-side error behavior, and the treatment of restricted transfers inside structured blocks.
3. Extend the form object model, object-handler continuation, and the event loop. Add arrays and driver-specific records for `AERROR()`. [AERROR()](https://www.vfphelp.com/vfp9/_5wn12ppbn.htm)
4. Wire the historical **Program Error** actions to debugger and continuation capabilities as those become available.
