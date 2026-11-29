# Visual FoxPro 9.0 SP2 coverage and implementation roadmap

Open **Help → Coverage** in either the desktop app or the loopback IDE. Search by name or documented identifier and filter by area and status. The records are versioned JSON delivered with the application and available offline. The original Help opens from each linked record.

| View | Source | What a row measures |
| --- | --- | --- |
| Help topics | [VFPX documentation index](vfp-help.json) and explicit topic reviews | One topic and its position in the published Help hierarchy |
| Roadmap | [Implementation inventory](implementation.json) | A deliverable with a current scope, prerequisites, source topics and an acceptance criterion |
| Conformance cases | [Case inventory](cases.json) | One testable workflow variant, command behavior or API contract |
| Errors | [VFPX numerical error index](vfp-errors.tsv) and [runtime mapping](errors.md) | One documented error number and any runtime condition wired to it |
| Menus | [Menu catalog](../ui/web/menu-catalog.json) | One action in its workspace context, including labeled Heritage extensions |

The snapshot covers every topic linked in the public VFPX table of contents. Use the published headings and IDs as source identifiers. Some pages contain many APIs or options, and some features appear across reference pages, examples and workflows. The **MAP-01** packet builds a finer inventory of canonical symbols, command variants, settings, object members and user workflows with many-to-many topic links. The UI currently counts topic, packet, conformance-case, error and menu records within their own views. A product-level compatibility percentage depends on an independently defined and audited denominator.

## Review and evidence rules

- **Unreviewed** means the topic has been indexed and awaits technical review.
- **Pending** means a review or roadmap item identifies missing behavior.
- **Partial** means a specific profile exists. Describe its limits and evidence explicitly.
- Each conformance case declares `evidence_class`. **Implemented-unverified** marks synthetic or implementation-derived coverage. **Spec-backed** marks expectations derived from linked published documentation. **Reference-verified** requires a recorded comparison with the target release.
- **Implemented** on a case records coverage within its declared scope. Closing a roadmap packet requires passing acceptance cases at the packet's required evidence tier across that scope. Menu status records the availability of the action in its stated context.
- Use independently authored synthetic fixtures for public regression tests. Link public descriptions and tests to topic IDs. Keep private reference artifacts and observations in the existing private evidence store. [Conformance policy](https://github.com/HeritageWare/foundation/blob/main/CONFORMANCE.md)
- Review topic statuses deliberately. Implementing part of a workflow may advance a packet without changing the status of every topic it cites.

## First parallel batch

| Packet | Initial implementation slice | Integration gate |
| --- | --- | --- |
| **PJX-01** | PJX/PJT empty-project writer, path handling and **File → New → Project** | Create, close and reopen in Heritage. Open the generated pair in VFP and exercise cancellation and existing names. |
| **PRG-02** | Call frames, procedure lookup and argument binding | Compare local/private/public visibility, return values and pass-by-reference. |
| **DATA-01** | Named read-only work areas and `USE` / `SELECT` commands | Open two DBFs with aliases, switch without moving either cursor and preserve physical record semantics. |
| **SQL-01** | Predicate parsing and three-valued filtering | Test precedence, NULL, padded strings and filtering across joins. Keep parser and executor changes in the SQL module. |
| **I18N-01** | Code-page fixtures and conversion contract | Start with round-trip test vectors, then agree on the shared xBase conversion boundary before integrating runtime changes. |
| **IO-01** | Scoped file handles and deterministic text output | Exercise open, read, write, close and failure paths with bounded local fixtures. |
| **BUILD-04** | Original FXP/APP format and loader research | Inventory public behavior and reference artifact versions and identify what the loader can validate unambiguously. |
| **MAP-01** | Canonical case inventory for command variants and APIs | Begin with the commands and functions used in the first batch. Give each independently testable operation a stable ID. |

Run **PRG-01** scalar and intrinsic-function work after the first PRG-02 changes establish the call contract, or assign separate implementation files. After **DATA-01**, start record writes (**DATA-02**) and read-only index navigation (**DATA-03**) in parallel. **OBJ-01** establishes the object contract for designer, form runtime and Automation work. The Roadmap view lists the subsequent designers, data/SQL, debugging, APIs, reports, and distribution work with prerequisites.

The shipped first-slice cases record synthetic evidence and the pending original-runtime gates. See the [compiled artifact research](compiled-artifacts.md) for the BUILD-04 loader criteria.

## Save, build, run and distribute

1. **Save the project.** Implement **PJX-01** and **PJX-02**. The generated PJX/PJT pair must preserve membership, Main, exclusions and paths when reopened. Project, File, Projects and ProjectHook behavior follows in **PJX-03**.
2. **Plan a build.** **BUILD-01** exposes Build Options, `BUILD PROJECT` and `Project.Build()`. Resolve the dependency graph, retain diagnostics for unresolved inputs, respect incremental and full rebuild rules, and test the error-file lifecycle. An unresolved reference during project creation and a missing required input during application build have distinct acceptance cases.
3. **Compile supported source.** **BUILD-02** introduces the compiler front end and a portable intermediate representation. Share semantics and test inputs with the interpreter. **BUILD-06** handles separate source adapters for code stored in designer assets, including write-back rules for memo sidecars.
4. **Run and distribute a Heritage application.** **BUILD-03** packages the compiled program and resources, and **BUILD-05** validates installation and startup on supported hosts. Start with an application that runs its configured Main and resolves a form and a table from a clean directory.
5. **Verify proprietary artifact compatibility.** **BUILD-04** studies reading and loading original FXP/APP assets in parallel. **BUILD-07** requires the original VFP to accept the FXP and APP produced by Heritage before making format compatibility claims. Verify EXE runtime requirements and Windows Automation artifacts, registration, and threading under their respective profiles. [BUILD APP](https://www.vfphelp.com/vfp9/_5wn12pctr.htm) · [COMPILE](https://www.vfphelp.com/vfp9/_5wn12pcx6.htm) · [BUILD EXE](https://www.vfphelp.com/vfp9/_5wn12pcuc.htm)

## Refresh the Help index

From the repository root, fetch the VFPX table of contents to a temporary file and run the importer. Review topic additions, removals and moves, and reconcile audited references before updating the snapshot. The stored SHA-256 identifies the input HTML. The importer extracts titles, identifiers and hierarchy.

```sh
toc=$(mktemp)
curl -fL https://www.vfphelp.com/vfp9/tableofcontents.htm -o "$toc"
python3 tools/coverage/import-vfp-help.py "$toc" coverage/vfp-help.json
rm "$toc"
```

[Source and license attribution](../THIRD_PARTY_NOTICES.md#visual-foxpro-help-topic-index)

## Refresh the numerical error index

```sh
error_index=$(mktemp)
curl -fsSL https://www.vfphelp.com/vfp9/_5wn12q0uf.htm -o "$error_index"
python3 tools/coverage/import-vfp-errors.py "$error_index" coverage/vfp-errors.tsv
rm "$error_index"
```

The importer retains numbered titles and topic paths, normalizes whitespace and sorts by number. Review the diff and recheck any mapped number against its reference. [Source and license attribution](../THIRD_PARTY_NOTICES.md#visual-foxpro-help-topic-index)
