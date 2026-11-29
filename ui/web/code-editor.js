(() => {
  "use strict";

  const helpBase = "https://www.vfphelp.com/vfp9/";
  const overview = "_5wn12p9ip";
  const core = new Set(("AND AS ASC ASCAN BEGIN BROWSE CASE CATCH CLEAR CLOSE COUNT CREATE DECLARE " +
    "DEFINE DELETED DIMENSION DISTINCT DO ELSE ENDCASE ENDDEFINE ENDDO ENDFOR ENDFUNC ENDIF ENDPROC " +
    "ENDSCAN ENDTRY EOF ERROR EXIT FINALLY FOR FROM FUNCTION GO GROUP HAVING IF INDEX INSERT JOIN " +
    "LOCAL LPARAMETERS LOOP NEXT NOT NULL ON OR ORDER OTHERWISE PARAMETERS PRIVATE PROCEDURE PUBLIC " +
    "READ RECCOUNT RELEASE REPLACE RETURN SCAN SEEK SELECT SET SKIP STORE THEN THROW TO TOP TRY " +
    "UPDATE USE WHERE WHILE WITH").split(" "));
  const signatures = {
    "ALLTRIM": "ALLTRIM(cExpression)",
    "IIF": "IIF(lExpression, eTrueResult, eFalseResult)",
    "LEN": "LEN(cExpression)",
    "LEFT": "LEFT(cExpression, nCharacters)",
    "SUBSTR": "SUBSTR(cExpression, nStart [, nCharacters])",
    "ERROR": "ERROR nErrorNumber [, cMessageText] | ERROR cMessageText",
    "DO FORM": "DO FORM FormName [WITH eParameterList] [NAME VarName [LINKED]] [TO VarName] [NOREAD]",
    "READ EVENTS": "READ EVENTS",
    "CLEAR EVENTS": "CLEAR EVENTS",
    "SELECT": "SELECT [ALL | DISTINCT] SelectList FROM TableList [WHERE Condition]",
    "USE": "USE [TableName [IN nWorkArea] [ALIAS AliasName]]",
  };
  const aliases = { TRY: "_5wn12pfte", CATCH: "_5wn12pfte", FINALLY: "_5wn12pfte", "CLEAR EVENTS": "_5wn12pcwd" };

  let catalog = new Map(Object.entries(aliases).map(([name, id]) => [name, { name, id, kind: "Command" }]));
  const fieldHelp = "_5wn12pbhl";
  const classes = new Map();
  let memberRequest;
  // Last project object index from a source open; reused to complete VCX classes inside stored methods.
  let projectObjects = null;
  let documentClasses = new Map();
  let catalogRequest;
  const dialog = document.getElementById("code-editor");
  const title = document.getElementById("code-title");
  const input = document.getElementById("code-input");
  const paint = document.getElementById("code-highlight");
  const lines = document.getElementById("code-lines");
  const caret = document.getElementById("code-position");
  const status = document.getElementById("code-status");
  const closeButton = document.getElementById("code-close");
  const findBar = document.getElementById("code-find-bar");
  const lineBar = document.getElementById("code-line-bar");
  const search = document.getElementById("code-find");
  const outline = document.getElementById("code-outline");
  const goto = document.getElementById("code-line-number");
  const suggestions = document.getElementById("code-suggestions");
  const info = document.getElementById("code-info");
  const help = document.getElementById("code-help");
  const titleIcon = dialog.querySelector(".mdi-titlebar use");

  let state;
  let opening = false;
  let choices = [];
  let selected = 0;
  let range;
  let words = [];
  let frame = 0;

  function loadCatalog() {
    catalogRequest ??= fetch("/vfp-help.json").then((response) => {
      if (!response.ok) throw new Error("Help index unavailable.");
      return response.json();
    }).then(({ topics }) => {
      for (const { id, title, kind } of topics) {
        const match = kind === "Functions" ? /^([A-Z][A-Z0-9_]*)\(\s*\) Function\b/.exec(title)
          : kind === "Commands" ? /^([A-Z][A-Z0-9_]*(?: [A-Z][A-Z0-9_]*)*) Command\b/.exec(title)
            : null;
        if (match) catalog.set(match[1], { name: match[1], id, kind: kind === "Functions" ? "Function" : "Command" });
      }
      if (state) schedulePaint();
    }).catch(() => { catalogRequest = undefined; });
    return catalogRequest;
  }

  function loadMembers() {
    memberRequest ??= fetch("/vfp-members.json").then((response) => {
      if (!response.ok) throw new Error("Member index unavailable.");
      return response.json();
    }).then((index) => {
      for (const [name, record] of Object.entries(index.classes)) {
        classes.set(name.toUpperCase(), record.members.map(([name, kind, id]) => ({ name, kind, id })));
      }
      if (state && document.activeElement === input) complete();
    }).catch(() => { memberRequest = undefined; });
    return memberRequest;
  }

  function indexObjects({ directory, source, files }) {
    const paths = new Map();
    const named = new Map();
    for (const { path, records } of files) {
      const file = { path, records, children: new Map() };
      paths.set(path.toUpperCase(), file);
      for (const record of records) {
        record.file = path.toUpperCase();
        record.path = [record.parent, record.name].filter(Boolean).join(".");
        const parent = record.parent.toUpperCase();
        if (!file.children.has(parent)) file.children.set(parent, []);
        file.children.get(parent).push(record);
        if (parent || !/\.vcx$/i.test(path)) continue;
        const name = record.name.toUpperCase();
        named.set(name, named.has(name) ? null : record);
      }
    }
    return { directory, source, paths, named };
  }

  function joinPath(directory, operand) {
    const parts = directory ? directory.split("/") : [];
    for (const part of operand.split(/[\\/]/)) {
      if (!part || part === ".") continue;
      if (part === "..") {
        if (!parts.length) return;
        parts.pop();
      } else parts.push(part);
    }
    return parts.join("/").toUpperCase();
  }

  function projectFile(operand, extension) {
    if (!operand || /^[\\/]|[:\0]/.test(operand)) return;
    const { directory, source, paths } = state.objectIndex;
    const name = operand.split(/[\\/]/).at(-1);
    if (name.includes(".") && !name.toLowerCase().endsWith("." + extension)) return;
    const path = name.includes(".") ? operand : operand + "." + extension;
    const sourceDirectory = source.includes("/") ? source.slice(0, source.lastIndexOf("/")) : "";
    for (const parent of [sourceDirectory, directory]) {
      const key = joinPath(parent, path);
      if (paths.has(key)) return paths.get(key);
    }
    if (/[\\/]/.test(path)) return;
    const matches = [...paths.values()].filter((file) =>
      file.path.split("/").at(-1).toUpperCase() === path.toUpperCase());
    if (matches.length === 1) return matches[0];
  }

  function unique(records, name) {
    const matches = (records ?? []).filter((record) => record.name.toUpperCase() === name);
    if (matches.length === 1) return matches[0];
  }

  function classType(name, library) {
    if (!name) return;
    const key = name.toUpperCase();
    if (library !== undefined) {
      return unique(projectFile(library, "vcx")?.children.get(""), key);
    }
    if (documentClasses.has(key) || classes.has(key)) return key;
    return state.objectIndex.named.has(key) ? state.objectIndex.named.get(key) : key;
  }

  const quotedOperand = /^(?:"([^"\n]*)"|'([^'\n]*)'|\[([^\]\n]*)\])/;

  function literal(text) {
    const match = quotedOperand.exec(text);
    return match && { value: match[1] ?? match[2] ?? match[3], rest: text.slice(match[0].length).trimStart() };
  }

  function fileOperand(text) {
    const match = /^[a-z0-9_./\\-]+(?=\s|$)/i.exec(text);
    return literal(text) ?? (match && { value: match[0], rest: text.slice(match[0].length).trimStart() });
  }

  function typeDeclaration(text) {
    const declaration = /^([a-z_]\w*)(?:\s+OF\s+(.+))?/i.exec(text);
    if (!declaration) return;
    return classType(declaration[1], declaration[2] === undefined ? undefined :
      fileOperand(declaration[2])?.value ?? "");
  }

  function classDeclarations(source) {
    const definitions = new Map();
    let current;
    let routine = false;
    for (const text of source.split("\n")) {
      const line = text.trim();
      const definition = /^DEFINE\s+CLASS\s+(\w+)\s+AS\s+(.+)/i.exec(line);
      if (definition) {
        current = { declaration: definition[2], members: [] };
        definitions.set(definition[1].toUpperCase(), current);
        routine = false;
      } else if (/^ENDDEFINE\b/i.test(line)) {
        current = undefined;
      } else if (current) {
        const method = /^(?:PROCEDURE|FUNCTION)\s+([a-z_]\w*)/i.exec(line);
        const property = !routine && /^(?:ADD\s+PROPERTY\s+)?([a-z_]\w*)\s*=/i.exec(line);
        const child = !routine && /^ADD\s+OBJECT\s+([a-z_]\w*)\s+AS\s+(.+)/i.exec(line);
        if (method) {
          routine = true;
          current.members.push({ name: method[1], kind: "Method", detail: "Document class method" });
        } else if (/^END(?:PROC|FUNC)\b/i.test(line)) routine = false;
        else if (property) current.members.push({ name: property[1], kind: "Property", detail: "Document class property" });
        else if (child) current.members.push({ name: child[1], kind: "Object", declaration: child[2] });
      }
    }
    return definitions;
  }

  function formReceiver(line) {
    const command = /^\s*DO\s+FORM\s+(.+)/i.exec(line);
    const operand = command && fileOperand(command[1]);
    if (!operand) return;
    // Leave quoted WITH arguments and comments out of the NAME clause search.
    const clauses = operand.rest.match(/"[^"]*"|'[^']*'|\[[^\]]*\]|&&.*|(?:^|\s)NAME\s+(?:m\.)?([a-z_]\w*)\b/gi);
    const name = clauses?.map((clause) => /^\s*NAME\s+(?:m\.)?([a-z_]\w*)$/i.exec(clause)?.[1]).find(Boolean);
    if (!name) return;
    const forms = projectFile(operand.value, "scx")?.records.filter((record) => record.base.toUpperCase() === "FORM");
    return [name.toUpperCase(), forms?.length === 1 ? forms[0] : undefined];
  }

  function constructorType(text) {
    const constructor = /^(CREATEOBJECT|NEWOBJECT)\s*\(\s*/i.exec(text);
    const name = constructor && literal(text.slice(constructor[0].length));
    if (!name) return;
    if (constructor[1].toUpperCase() === "NEWOBJECT" && name.rest.startsWith(",")) {
      return classType(name.value, literal(name.rest.slice(1).trimStart())?.value ?? "");
    }
    return classType(name.value);
  }

  function objectType(receiver, end) {
    if (receiver === "_SCREEN" || receiver === "_VFP") return receiver;
    if (end >= 131072) return;
    const main = new Map();
    let scope = main;
    let currentClass;
    for (const line of input.value.slice(0, end).split("\n")) {
      const definition = /^\s*DEFINE\s+CLASS\s+(\w+)\s+AS\s+\w+/i.exec(line);
      if (definition) currentClass = definition[1].toUpperCase();
      if (/^\s*ENDDEFINE\b/i.test(line)) currentClass = undefined;
      if (/^\s*(?:PROCEDURE|FUNCTION)\b/i.test(line)) scope = new Map();
      if (/^\s*END(?:PROC|FUNC|DEFINE)\b/i.test(line)) scope = main;
      const decl = /^\s*(?:LOCAL|LPARAMETERS|PARAMETERS|PRIVATE|PUBLIC)\s+(.+)/i.exec(line);
      if (decl) {
        const parts = decl[1].match(/(?:"[^"]*"|'[^']*'|\[[^\]]*\]|[^,"'\[])+/g) ?? [];
        for (const part of parts) {
          const variable = /^\s*([a-z_]\w*)(?:\s+AS\s+(.+))?/i.exec(part);
          if (variable) scope.set(variable[1].toUpperCase(), { type: typeDeclaration(variable[2] ?? ""), declared: Boolean(variable[2]) });
        }
      }
      const form = formReceiver(line);
      if (form) {
        scope.set(form[0], { type: form[1] });
        continue;
      }
      const assignment = /^\s*(?:m\.)?([a-z_]\w*)\s*=(?!=)\s*(.*)/i.exec(line);
      if (assignment) {
        const name = assignment[1].toUpperCase();
        if (scope.get(name)?.declared) continue;
        scope.set(name, { type: constructorType(assignment[2]) });
      }
    }
    // Inside a stored SCX method, THIS and THISFORM resolve to the edited object and its form.
    if (receiver === "THIS") return currentClass ?? state.scope?.this;
    if (receiver === "THISFORM") return classLineage(currentClass).includes("FORM") ? currentClass : state.scope?.thisform;
    return scope.get(receiver)?.type;
  }

  function classLineage(type) {
    const seen = new Set();
    let base;
    while (type && !seen.has(type) && seen.size < 32) {
      seen.add(type);
      if (typeof type === "string") {
        type = typeDeclaration(documentClasses.get(type)?.declaration ?? "");
      } else {
        base = type.base.toUpperCase();
        const file = state.objectIndex.paths.get(type.library?.toUpperCase());
        const parent = unique(file?.children.get(""), type.class.toUpperCase());
        type = parent?.base.toUpperCase() === base ? parent : base;
      }
    }
    if (base && !seen.has(base)) seen.add(base);
    return [...seen];
  }

  function classMembers(type) {
    const entries = new Map();
    const lineage = classLineage(type);
    const native = classes.get(lineage.findLast((ancestor) =>
      typeof ancestor === "string" && classes.has(ancestor)));
    const documented = new Map(native?.map((entry) => [entry.name.toUpperCase(), entry]));
    function add(entry) {
      const key = entry.name.toUpperCase();
      if (!entries.has(key)) entries.set(key, entry);
    }
    for (const ancestor of lineage) {
      if (typeof ancestor === "string") {
        for (const entry of documentClasses.get(ancestor)?.members ?? classes.get(ancestor) ?? []) {
          add(entry);
        }
        continue;
      }
      const file = state.objectIndex.paths.get(ancestor.file);
      for (const child of file.children.get(ancestor.path.toUpperCase()) ?? []) {
        add({ name: child.name, kind: "Object", type: child, detail: `${child.name} · ${child.class || child.base}` });
      }
      for (const [names, kind] of [[ancestor.properties, "Property"], [ancestor.methods, "Method"]]) {
        for (const name of names) {
          const entry = documented.get(name.toUpperCase());
          add(entry ?? { name, kind, detail: `${ancestor.name}.${name} · ${kind}` });
        }
      }
    }
    return [...entries.values()];
  }

  function fieldEntries(area, kind) {
    return (area?.fields ?? [])
      .filter((field) => !kind || field.kind === kind)
      .filter((field) => /^[a-z_][a-z0-9_]*$/i.test(field.name))
      .map(({ name, kind, width, decimals }) => ({
        name, kind: "Field", id: fieldHelp,
        detail: `${area.alias}.${name} · ${kind}(${width}${decimals ? ", " + decimals : ""})`,
      }));
  }

  function qualifiedContext(before, prefix, end) {
    const match = /(?:^|[^a-z0-9_.])(?:(m)\.)?([a-z_]\w*(?:\.[a-z_]\w*)*)(\.|->)$/i.exec(before.slice(0, before.length - prefix.length));
    if (!match) return null;
    const [, memory, raw, separator] = match;
    const [receiver, ...members] = raw.toUpperCase().split(".");
    if (!memory && receiver === "M" && separator === "." && !members.length) return words.filter((entry) => entry.kind === "Variable");
    const area = !memory && !members.length && state.workAreas.find((area) => area.alias.toUpperCase() === receiver);
    if (area || separator === "->") return fieldEntries(area);
    let type = objectType(receiver, end);
    for (const member of members) {
      const child = classMembers(type).find((entry) => entry.name.toUpperCase() === member);
      type = child?.type ?? typeDeclaration(child?.declaration ?? "");
      if (!type) return [];
    }
    return classMembers(type);
  }

  function tokenize(source, target) {
    const fragment = document.createDocumentFragment();
    const emit = (text, style) => {
      if (!style) {
        fragment.append(text);
        return;
      }
      const span = document.createElement("span");
      span.className = `vfp-${style}`;
      span.textContent = text;
      fragment.append(span);
    };
    if (source.length > 131072) {
      target.textContent = source;
      return;
    }
    const tokens = /&&[^\n]*|"[^"\n]*(?:"|$)|'[^'\n]*(?:'|$)|\[[^\]\n]*\]|\.(?:T|F|NULL|AND|OR|NOT)\.|\b(?:0x[0-9a-f]+|\d+(?:\.\d*)?(?:e[+-]?\d+)?)\b|[a-z_][a-z0-9_]*|[^\S\n]+|[^\n]/gi;
    const output = source.replace(/\r\n?/g, "\n").split("\n");
    for (const [index, line] of output.entries()) {
      if (index) emit("\n");
      if (/^\s*(?:\*|NOTE(?:\s|$))/i.test(line)) {
        emit(line, "comment");
        continue;
      }
      let pending = "";
      for (const match of line.matchAll(tokens)) {
        const token = match[0];
        const name = token.toUpperCase();
        const style = token.startsWith("&&") ? "comment"
          : /^["']/.test(token) || (token.startsWith("[") && !/[\w)\]]/.test(line[match.index - 1] ?? "")) ? "string"
          : /^[\d.]/.test(token) && token !== "." ? "literal"
          : core.has(name) || catalog.has(name) ? catalog.get(name)?.kind === "Function" ? "function" : "keyword"
          : null;
        if (style) {
          if (pending) emit(pending);
          pending = "";
          emit(token, style);
        } else pending += token;
      }
      if (pending) emit(pending);
    }
    target.replaceChildren(fragment);
  }

  function preview(target, text, filename) {
    if (!/\.txt$/i.test(filename)) {
      tokenize(text, target);
      const original = text;
      loadCatalog()?.then(() => {
        if (target.textContent === original.replace(/\r\n?/g, "\n")) tokenize(original, target);
      });
    } else target.textContent = text;
  }

  function updateSymbols() {
    const symbols = new Map();
    const routines = [];
    documentClasses = new Map();
    if (!state.code || input.value.length >= 131072) {
      words = [];
      outline.replaceChildren(new Option("Procedures and functions", ""));
      return;
    }
    documentClasses = classDeclarations(input.value);
    for (const [index, line] of input.value.split("\n").entries()) {
      const declaration = /^\s*(PROCEDURE|FUNCTION|LOCAL|LPARAMETERS|PARAMETERS|PRIVATE|PUBLIC)\s+(.+)/i.exec(line);
      if (!declaration) continue;
      const [, keyword, content] = declaration;
      const routine = /^(PROCEDURE|FUNCTION)$/i.test(keyword);
      for (const part of routine ? [content] : content.split("&&")[0].split(",")) {
        const name = /^\s*([a-z_][a-z0-9_]*)/i.exec(part)?.[1];
        if (!name) continue;
        symbols.set(name.toUpperCase(), { name, kind: routine ? "Routine" : "Variable" });
        if (routine) routines.push(new Option(name, index + 1));
      }
    }
    words = [...symbols.values()];
    const current = outline.value;
    outline.replaceChildren(new Option("Procedures and functions", ""), ...routines);
    if (routines.some((option) => option.value === current)) outline.value = current;
  }

  // Tools → Document View: PROCEDURE, FUNCTION and DEFINE CLASS declarations with their physical lines.
  function outlineSymbols() {
    if (!state?.code || input.value.length >= 131072) return [];
    const symbols = [];
    let inClass = false;
    for (const [index, text] of input.value.split("\n").entries()) {
      const definition = /^\s*DEFINE\s+CLASS\s+([a-z_]\w*)(?:\s+AS\s+([a-z_]\w*))?/i.exec(text);
      if (definition) {
        symbols.push({ kind: "class", name: definition[1], base: definition[2] ?? "", line: index + 1, depth: 0 });
        inClass = true;
      } else if (/^\s*ENDDEFINE\b/i.test(text)) {
        inClass = false;
      } else {
        const routine = /^\s*(?:(?:PROTECTED|HIDDEN)\s+)?(PROCEDURE|PROC|FUNCTION|FUNC)\s+([a-z_][\w.]*)/i.exec(text);
        if (routine) {
          symbols.push({
            kind: /^PROC/i.test(routine[1]) ? "procedure" : "function", name: routine[2], line: index + 1, depth: inClass ? 1 : 0,
          });
        }
      }
    }
    return symbols;
  }

  function announce() {
    document.dispatchEvent(new CustomEvent("heritage-document-change", { detail: { source: "code" } }));
  }

  function syncScroll() {
    paint.scrollTop = lines.scrollTop = input.scrollTop;
    paint.scrollLeft = input.scrollLeft;
  }

  if (typeof ResizeObserver === "function") {
    new ResizeObserver(() => syncScroll()).observe(input);
  }

  function schedulePaint() {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      if (!state) return;
      const painting = state.code && input.value.length < 131072;
      if (painting) tokenize(input.value + "\n", paint);
      lines.hidden = input.value.length >= 131072;
      lines.textContent = lines.hidden ? "" : Array.from({ length: input.value.split("\n").length }, (_, index) => `${state.bookmarks.has(index + 1) ? "● " : "  "}${index + 1}`).join("\n");
      input.classList.toggle("syntax-active", painting);
      if (!painting) paint.replaceChildren();
      syncScroll();
    });
  }

  function activeLine() {
    const source = input.value;
    const end = input.selectionStart;
    const start = end === 0 ? 0 : source.lastIndexOf("\n", end - 1) + 1;
    const after = source.indexOf("\n", end);
    return { text: source.slice(start, after < 0 ? source.length : after), start, end, before: source.slice(start, end) };
  }

  function contextTopic() {
    if (!state?.code) return null;
    const { text, start, end, before } = activeLine();
    const column = end - start;
    const left = /[a-z0-9_]*$/i.exec(before)[0];
    const right = /^[a-z0-9_]*/i.exec(text.slice(column))[0];
    const qualified = qualifiedContext(before, left, end);
    if (qualified) return qualified.find((entry) => entry.name.toUpperCase() === (left + right).toUpperCase()) ?? null;
    const called = [...before.matchAll(/\b([a-z_][a-z0-9_]*)\s*\([^)]*$/gi)].at(-1)?.[1]?.toUpperCase();
    const command = text.trimStart().toUpperCase();
    const compounds = command.match(/^[A-Z_]+(?: +[A-Z_]+){0,3}/)?.[0].split(/ +/) ?? [];
    while (compounds.length > 1) {
      const entry = catalog.get(compounds.join(" "));
      if (entry && column <= text.indexOf(text.trimStart()) + compounds.join(" ").length) return entry;
      compounds.pop();
    }
    const word = catalog.get((left + right).toUpperCase());
    return (called && catalog.get(called)) || word ||
      (before.endsWith(" ") ? catalog.get(command.trim()) : null);
  }

  function showInfo(entry) {
    info.textContent = entry ? entry.detail ?? signatures[entry.name] ?? `${entry.name} · ${entry.kind}` : "";
    info.hidden = !entry;
    const id = entry?.id ?? contextTopic()?.id ?? overview;
    help.href = helpBase + id + ".htm";
  }

  function position() {
    const { start, end } = activeLine();
    const row = input.value.slice(0, start).split("\n").length;
    caret.textContent = `Line ${row}, Column ${end - start + 1}`;
    if (!choices.length) showInfo(contextTopic());
  }

  function hideSuggestions() {
    choices = [];
    suggestions.hidden = true;
    suggestions.replaceChildren();
    input.setAttribute("aria-expanded", "false");
    input.removeAttribute("aria-activedescendant");
    showInfo(contextTopic());
  }

  function inCommentOrString(before) {
    if (/^\s*(?:\*|NOTE(?:\s|$))/i.test(before)) return true;
    let close = null;
    for (let index = 0; index < before.length; index++) {
      const ch = before[index];
      if (close) {
        if (ch === close) close = null;
      } else if (ch === "'" || ch === '"') close = ch;
      else if (ch === "[" && !/[\w)\]]/.test(before[index - 1] ?? "")) close = "]";
      else if (ch === "&" && before[index + 1] === "&") return true;
    }
    return close !== null;
  }

  function complete(manual = false) {
    if (!state?.code || input.selectionStart !== input.selectionEnd) return hideSuggestions();
    const { before, end } = activeLine();
    if (inCommentOrString(before)) return hideSuggestions();
    const prefix = /[a-z_][a-z0-9_]*$/i.exec(before)?.[0] ?? "";
    const qualified = qualifiedContext(before, prefix, end);
    const fieldCommand = /^\s*(REPLACE|MODIFY\s+MEMO|MODIFY\s+GENERAL)\s+[a-z0-9_]*$/i.exec(before);
    const command = fieldCommand?.[1].toUpperCase();
    const current = state.workAreas.find((area) => area.selected);
    const fields = command && current ? fieldEntries(current, command.endsWith("MEMO") ? "M" :
      command.endsWith("GENERAL") ? "G" : undefined) : null;
    const typed = /^\s*(?:LOCAL|LPARAMETERS|PARAMETERS|PRIVATE|PUBLIC|DEFINE\s+CLASS|ADD\s+OBJECT)\s+.*\sAS\s+[a-z0-9_]*$/i.test(before);
    const projectClasses = typed ? [...state.objectIndex.named.values()].filter(Boolean).map((record) => ({
      name: record.name, kind: "Class", detail: `${record.name} · ${record.base}`,
    })) : null;
    const contextual = qualified ?? fields ?? projectClasses;
    const compound = before.trimStart();
    const entries = contextual ?? [...catalog.values(), ...words];
    const multi = !contextual && /^[a-z_]+(?: +[a-z0-9_]*)+$/i.test(compound)
      && entries.some((entry) => entry.name.startsWith(compound.toUpperCase()));
    const search = multi ? compound.toUpperCase() : prefix.toUpperCase();
    if (!manual && !contextual && search.trim().length < 2) return hideSuggestions();
    range = [end - search.length, end];
    choices = entries.filter((entry) => entry.name.toUpperCase().startsWith(search)
      && entry.name.toUpperCase() !== search)
      .sort((a, b) => a.name.localeCompare(b.name));
    if (!contextual) choices = choices.slice(0, 9);
    if (!choices.length) return hideSuggestions();
    showChoices();
  }

  function showChoices() {
    suggestions.replaceChildren(...choices.map((entry, index) => {
      const choice = document.createElement("div");
      choice.id = `code-choice-${index}`;
      choice.dataset.index = index;
      choice.setAttribute("role", "option");
      choice.setAttribute("aria-selected", "false");
      const name = document.createElement("span");
      name.textContent = entry.name;
      const type = document.createElement("small");
      type.textContent = entry.kind;
      choice.append(name, type);
      return choice;
    }));
    suggestions.hidden = false;
    input.setAttribute("aria-expanded", "true");
    suggestions.scrollTop = 0;
    selectChoice(0);
  }

  function selectChoice(index) {
    suggestions.children[selected]?.setAttribute("aria-selected", "false");
    selected = index;
    const choice = suggestions.children[selected];
    choice.setAttribute("aria-selected", "true");
    input.setAttribute("aria-activedescendant", choice.id);
    choice.scrollIntoView({ block: "nearest" });
    showInfo(choices[selected]);
  }

  function insert(text, start = input.selectionStart, end = input.selectionEnd) {
    input.setSelectionRange(start, end);
    if (!document.execCommand("insertText", false, text)) {
      input.setRangeText(text, start, end, "end");
      changed();
    }
    hideSuggestions();
    position();
  }

  function accept() {
    const entry = choices[selected];
    if (entry) insert(entry.name, ...range);
  }

  function note(message, error = false) {
    status.textContent = message;
    status.classList.toggle("error", error);
  }

  function dirty() {
    return Boolean(state && state.baseline !== input.value);
  }

  function sync() {
    closeButton.disabled = Boolean(state?.saving);
    state?.notify();
  }

  function updateBookmarks() {
    const draft = input.value;
    if (draft === state.lastText) return;
    if (state.bookmarks.size) {
      const before = state.lastText.split("\n");
      const after = draft.split("\n");
      let sameStart = 0;
      let sameEnd = 0;
      while (sameStart < Math.min(before.length, after.length) && before[sameStart] === after[sameStart]) sameStart++;
      while (sameEnd < Math.min(before.length, after.length) - sameStart &&
             before.at(-sameEnd - 1) === after.at(-sameEnd - 1)) sameEnd++;
      const moved = new Set();
      for (const row of state.bookmarks) {
        if (row <= sameStart) moved.add(row);
        else if (row > before.length - sameEnd) moved.add(row + after.length - before.length);
        else if (row <= after.length - sameEnd) moved.add(row);
      }
      state.bookmarks = moved;
    }
    state.lastText = draft;
  }

  function currentRow() {
    return input.value.slice(0, activeLine().start).split("\n").length;
  }

  function bookmark() {
    const row = currentRow();
    const marked = state.bookmarks.has(row);
    if (marked) state.bookmarks.delete(row);
    else state.bookmarks.add(row);
    schedulePaint();
    note(marked ? `Bookmark removed from line ${row}.` : `Bookmark added on line ${row}.`);
  }

  function moveBookmark(previous) {
    const sorted = [...state.bookmarks].sort((a, b) => previous ? b - a : a - b);
    if (!sorted.length) return note("No bookmarks in this source file.");
    const row = currentRow();
    goToLine(sorted.find((index) => previous ? index < row : index > row) ?? sorted[0]);
  }

  function showBar(bar, field) {
    findBar.hidden = bar !== findBar;
    lineBar.hidden = bar !== lineBar;
    field.focus();
    field.select?.();
  }

  function hideBars() {
    findBar.hidden = lineBar.hidden = true;
  }

  function focusFind() {
    showBar(findBar, search);
  }

  function changed() {
    if (!state) return;
    updateBookmarks();
    schedulePaint();
    updateSymbols();
    note(dirty() ? "Unsaved changes." : "");
    sync();
    position();
    announce();
  }

  async function refreshWorkAreas(manual = false) {
    const owner = state;
    if (!owner?.code) return;
    try {
      const response = await fetch("/api/source/work-areas", { redirect: "error" });
      if (!response.ok) return;
      const areas = await response.json();
      if (state !== owner) return;
      if (JSON.stringify(areas) !== JSON.stringify(owner.workAreas)) {
        owner.workAreas = areas;
        if (document.activeElement === input && (manual || choices.length)) complete(manual);
      }
    } catch {
      // Keep the last work-area snapshot if the workspace is temporarily unreachable.
    }
  }

  async function request(action, body, base = "/api/source") {
    const response = await fetch(`${base}/${action}`, {
      method: "POST", redirect: "error",
      headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
      body,
    });
    if (!response.ok) throw new Error(await response.text());
    return response.json();
  }

  async function open(project, member, notify, refresh) {
    if (state || opening) return;
    opening = true;
    try {
      const result = await request("open", `${project}:${member.id}`);
      projectObjects = result.objects;
      titleIcon?.setAttribute("href", "#icon-program-prg");
      state = { ...result, objectIndex: indexObjects(result.objects), baseline: result.text, lastText: result.text, bookmarks: new Set(), notify, refresh, project, member, code: !/\.txt$/i.test(member.name), focus: document.activeElement };
      title.textContent = member.name;
      input.value = result.text;
      input.setSelectionRange(0, 0);
      search.value = goto.value = "";
      note("");
      hideBars();
      dialog.show();
      input.focus();
      hideSuggestions();
      changed();
      loadCatalog();
      loadMembers();
    } catch (error) {
      note(error.message, true);
    } finally {
      opening = false;
    }
  }

  // Stored SCX methods: the designer's objects form the completion index for THIS, THISFORM and children.
  function methodIndex(context) {
    const [form, ...controls] = context.objects;
    const path = context.member.name.replaceAll("\\", "/");
    const record = (object, parent) => ({
      name: object.name, parent, base: object.class, class: object.class, library: null,
      properties: [], methods: [...(object.methods ?? [])],
    });
    const records = form ? [record(form, ""), ...controls.map((object) => record(object, form.name))] : [];
    const files = (projectObjects?.files ?? []).filter((file) => file.path.toUpperCase() !== path.toUpperCase());
    const index = indexObjects({ directory: projectObjects?.directory ?? "", source: path, files: [...files, { path, records }] });
    const at = Math.max(0, context.objects.findIndex((object) => object.row === context.row));
    return { index, scope: { thisform: records[0], this: records[at] } };
  }

  function sameMethod(key, endpoint = "/api/designer/method") {
    const method = state?.method;
    return Boolean(method && key && method.endpoint === endpoint && method.designer === key.designer &&
      method.row === key.row && method.name.toUpperCase() === key.name.toUpperCase());
  }

  async function openMethod(load, context) {
    if (opening) return false;
    if (sameMethod(context.key, context.endpoint)) {
      window.workspaceWindows?.activate(dialog);
      input.focus();
      return true;
    }
    if (state) {
      close();
      if (state) return false;
    }
    opening = true;
    try {
      const [result, workAreas] = await Promise.all([load(), fetch("/api/source/work-areas", { redirect: "error" })
        .then((response) => response.ok ? response.json() : []).catch(() => [])]);
      const { index, scope } = methodIndex({ ...context, row: result.row });
      titleIcon?.setAttribute("href", "#icon-method-box");
      state = {
        // Class Designer methods save through their own endpoint; Form Designer methods use the default one.
        method: { designer: result.designer, row: result.row, name: result.method, object: result.object,
          endpoint: context.endpoint ?? "/api/designer/method" },
        objectIndex: index, scope, workAreas, baseline: result.body, lastText: result.body, bookmarks: new Set(),
        notify: context.notify, refresh: context.refresh ?? (() => {}), saved: false, onSaved: context.onSaved,
        project: context.project, member: context.member, code: true, focus: document.activeElement,
      };
      title.textContent = `${context.formName} - ${result.object}.${result.method}`;
      input.value = result.body;
      input.setSelectionRange(0, 0);
      search.value = goto.value = "";
      note("");
      hideBars();
      dialog.show();
      window.workspaceWindows?.activate(dialog);
      input.focus();
      hideSuggestions();
      changed();
      loadCatalog();
      loadMembers();
      return true;
    } catch (error) {
      note(error.message, true);
      return false;
    } finally {
      opening = false;
    }
  }

  async function save() {
    if (!dirty() || state.saving) return;
    const draft = input.value;
    const owner = state;
    state.saving = true;
    input.readOnly = true;
    sync();
    try {
      if (owner.method) {
        const { designer, row, name, endpoint } = owner.method;
        const result = await request("save", `${designer}\n${row}\n${name}\n${draft}`, endpoint);
        owner.baseline = draft;
        owner.saved = true;
        owner.onSaved?.(result);
        if (state === owner) note("Method saved.");
        return;
      }
      await request("save", `${state.id}\n${draft}`);
      state.baseline = draft;
      state.saved = true;
      note("Source saved.");
    } catch (error) {
      note(error.message, true);
    } finally {
      input.readOnly = false;
      state.saving = false;
      sync();
    }
  }

  function revert() {
    if (!dirty() || state.saving || !window.confirm(`Discard unsaved ${state.method ? "method" : "source"} changes?`)) return;
    input.value = state.baseline;
    changed();
    hideSuggestions();
  }

  function close() {
    if (!state || state.saving) return;
    if (dirty() && !window.confirm(`Discard unsaved ${state.method ? "method" : "source"} changes?`)) return;
    const previous = state;
    state = null;
    hideSuggestions();
    hideBars();
    dialog.close();
    note("");
    caret.textContent = "";
    previous.focus?.focus();
    previous.notify();
    if (previous.saved) previous.refresh();
    announce();
  }

  function find() {
    if (!search.value) return;
    const query = search.value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const pattern = new RegExp(query, "giu");
    pattern.lastIndex = input.selectionEnd;
    const match = pattern.exec(input.value) ?? pattern.exec(input.value);
    if (!match) return note("No matching text.", true);
    selectRange(match.index, match.index + match[0].length);
    note("");
  }

  function selectRange(start, end) {
    input.focus();
    input.setSelectionRange(start, end);
    const row = input.value.slice(0, start).split("\n").length;
    const height = Number.parseFloat(getComputedStyle(input).lineHeight);
    input.scrollTop = Math.max(0, (row - 3) * height);
    syncScroll();
    hideSuggestions();
    position();
  }

  function goToLine(number) {
    const all = input.value.split("\n");
    if (!Number.isInteger(number) || number < 1 || number > all.length) {
      return note(`Enter a line from 1 to ${all.length}.`, true);
    }
    const at = all.slice(0, number - 1).reduce((offset, line) => offset + line.length + 1, 0);
    selectRange(at, at);
    input.scrollLeft = 0;
    syncScroll();
    note("");
  }

  input.addEventListener("input", (event) => {
    changed();
    if (event.isComposing) hideSuggestions();
    else complete();
  });
  input.addEventListener("scroll", syncScroll);
  input.addEventListener("focus", () => refreshWorkAreas());
  input.addEventListener("click", () => { hideSuggestions(); position(); });
  input.addEventListener("keyup", (event) => {
    if (["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) hideSuggestions();
    position();
  });
  input.addEventListener("keydown", (event) => {
    if (event.isComposing || input.readOnly) return;
    const key = event.key;
    if (event.ctrlKey && (key === " " || key.toLowerCase() === "j")) {
      event.preventDefault();
      complete(true);
      refreshWorkAreas(true);
    } else if (event.ctrlKey && key.toLowerCase() === "i") {
      event.preventDefault();
      hideSuggestions();
    } else if (key === "F2" && event.altKey && event.shiftKey) {
      event.preventDefault();
      bookmark();
    } else if (key === "F2" && !event.altKey && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      moveBookmark(event.shiftKey);
    } else if (key === "F3" && !event.shiftKey) {
      event.preventDefault();
      find();
    } else if (key === "F1") {
      event.preventDefault();
      help.click();
    } else if (choices.length && ["ArrowDown", "ArrowUp", "PageDown", "PageUp"].includes(key)) {
      event.preventDefault();
      const delta = key === "ArrowDown" ? 1 : key === "ArrowUp" ? -1 : key === "PageDown" ? 5 : -5;
      selectChoice(Math.max(0, Math.min(choices.length - 1, selected + delta)));
    } else if (choices.length && ["Tab", "Enter"].includes(key) && !event.shiftKey) {
      event.preventDefault();
      accept();
    } else if (key === "Tab" && !event.shiftKey && !event.metaKey && !event.ctrlKey && state.code) {
      event.preventDefault();
      insert("\t");
    } else if (key === "Escape" && choices.length) {
      event.preventDefault();
      event.stopPropagation();
      hideSuggestions();
    } else if (key === "Enter" && !event.ctrlKey && !event.metaKey && state.code) {
      event.preventDefault();
      const indent = /^\s*/.exec(activeLine().before)[0];
      insert("\n" + indent);
    }
  });
  dialog.addEventListener("keydown", (event) => {
    if (!(event.ctrlKey || event.metaKey) || event.isComposing || event.altKey) return;
    switch (event.key.toLowerCase()) {
      case "f": focusFind(); break;
      case "s": save(); break;
      case "w": close(); break;
      default: return;
    }
    event.preventDefault();
  });
  dialog.addEventListener("cancel", (event) => { event.preventDefault(); close(); });
  suggestions.addEventListener("mousedown", (event) => event.preventDefault());
  suggestions.addEventListener("click", (event) => {
    const option = event.target.closest("[data-index]");
    if (option) { selected = Number(option.dataset.index); accept(); }
  });
  help.addEventListener("click", (event) => {
    const docs = window.webkit?.messageHandlers?.openDocumentation;
    if (docs) {
      event.preventDefault();
      docs.postMessage(help.href);
    }
  });
  search.addEventListener("keydown", (event) => {
    if (event.key === "Enter") { event.preventDefault(); find(); }
  });
  goto.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      goToLine(Number(goto.value));
      if (document.activeElement === input) lineBar.hidden = true;
    }
  });
  for (const bar of [findBar, lineBar]) {
    bar.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      bar.hidden = true;
      input.focus();
    });
    bar.querySelector("[data-popup-close]").addEventListener("click", () => {
      bar.hidden = true;
      input.focus();
    });
  }
  outline.addEventListener("change", () => {
    if (!outline.value) return;
    goToLine(Number(outline.value));
    if (document.activeElement === input) lineBar.hidden = true;
  });
  document.getElementById("code-find-next").addEventListener("click", find);
  closeButton.addEventListener("click", close);
  window.addEventListener("beforeunload", (event) => {
    if (dirty()) { event.preventDefault(); event.returnValue = ""; }
  });
  window.codeEditor = { open, openMethod, close, save, revert, preview, focusFind, bookmark,
    outline: outlineSymbols,
    insertSnippet(text) {
      if (!state || state.saving || !state.code) return false;
      window.workspaceWindows?.open(dialog);
      input.focus();
      insert(text);
      return true;
    },
    get title() { return state ? title.textContent : ""; },
    jumpToLine(number) {
      if (!state) return;
      window.workspaceWindows?.activate(dialog);
      hideBars();
      goToLine(number);
    },
    get method() { return state?.method ? { ...state.method } : null; },
    focusLine() { showBar(lineBar, goto); }, members() { input.focus(); complete(true); refreshWorkAreas(true); },
    quickInfo() { input.focus(); hideSuggestions(); }, get active() { return Boolean(state); }, get dirty() { return dirty(); },
    get member() { return state?.member ?? null; }, get project() { return state?.project ?? null; } };
})();
