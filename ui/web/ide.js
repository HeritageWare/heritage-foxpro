(() => {
  "use strict";

  const picker = document.getElementById("project-picker");
  const newFile = document.getElementById("new-file");
  const createProject = document.getElementById("create-project");
  const projectName = document.getElementById("new-project-name");
  const createStatus = document.getElementById("create-project-status");
  const chooseDirectory = document.getElementById("choose-project-directory");
  const memberEditor = document.getElementById("project-member-edit");
  const memberFile = document.getElementById("project-member-file");
  const memberPathLabel = document.getElementById("project-member-path-label");
  const memberEditStatus = document.getElementById("project-member-edit-status");
  const buildPlan = document.getElementById("project-build-plan");
  const buildStatus = document.getElementById("project-build-plan-status");
  const buildOutput = document.getElementById("project-build-plan-output");
  let memberEdit;
  let editingMember = false;
  const folderPicker = window.webkit?.messageHandlers?.chooseProjectFolder;
  let canCreate = false;
  let creating = false;
  const projectPath = document.getElementById("project-path");
  const projectStatus = document.getElementById("project-status");
  const tabs = document.getElementById("project-tabs");
  const commandWindow = document.getElementById("command-window");
  const commandInput = document.getElementById("command-input");
  const commandHistory = document.getElementById("command-history");
  const projectState = window.webkit?.messageHandlers?.projectState;
  const search = document.getElementById("member-search");
  const memberList = document.getElementById("member-list");
  const projectActions = document.getElementById("project-actions");
  const memberCount = document.getElementById("member-count");
  const memberTitle = document.getElementById("member-title");
  const memberKind = document.getElementById("member-kind");
  const memberFlags = document.getElementById("member-flags");
  const memberStatus = document.getElementById("member-status");
  const viewTitle = document.getElementById("view-title");
  const browseWindow = document.getElementById("browse-window");
  const browseTitle = document.getElementById("browse-title");
  const browseTable = document.getElementById("browse-table");
  const browseStatus = document.getElementById("browse-status");
  const browsePrevious = document.getElementById("browse-previous");
  const browseNext = document.getElementById("browse-next");
  const doWindow = document.getElementById("do-window");
  const doPicker = document.getElementById("do-member");
  let browseRequest;
  let browseStart = 0;
  const assetText = document.getElementById("asset-text");
  const preview = document.getElementById("form-preview");
  const modifyButton = document.getElementById("modify-member");
  const browseButton = document.getElementById("browse-member");
  const runProjectButton = document.getElementById("run-project");
  const runButton = document.getElementById("run-member");
  const outputStatus = document.getElementById("output-status");
  const outputDiagnostic = document.getElementById("output-diagnostic");
  const outputText = document.getElementById("output-text");
  const outputLink = document.getElementById("output-link");

  const viewNames = new Map([
    ["form", "SCX Layout Preview"],
    ["source", "Source"],
    ["table", "DBF Inspection"],
    ["metadata", "Metadata"],
  ]);
  let project = null;
  let projectRequest = null;
  let entries = [];
  let member = null;
  let memberRequest = null;
  let running = false;
  let category = "All";
  const collapsedGroups = new Set();
  const commandLines = [];
  let commandCursor = 0;
  let commandPending = false;

  function showCommand() {
    commandWindow.hidden = false;
    window.workspaceWindows.sync();
    commandInput.focus();
  }

  function hideCommand() {
    commandWindow.hidden = true;
    const shortcut = document.getElementById("show-command");
    (shortcut.getClientRects().length ? shortcut : document.querySelector(".menu-heading"))?.focus();
  }

  function showProject() {
    hideCommand();
    picker.focus();
  }

  function writeCommand(text, className) {
    if (!text) return;
    const displayLimit = 65536;
    const visible = text.length > displayLimit
      ? `${text.slice(0, displayLimit)}
[Display limit reached.]`
      : text;
    appendCommandEntry(element("pre", visible, className));
  }

  function appendCommandEntry(entry) {
    commandHistory.append(entry);
    while (commandHistory.childElementCount > 120) commandHistory.firstElementChild.remove();
    commandHistory.scrollTop = commandHistory.scrollHeight;
  }

  function renderDiagnostic(diagnostic) {
    const section = element("div", "", "program-diagnostic");
    const heading = diagnostic.code != null ? `Program Error · VFP ${diagnostic.code}` :
      diagnostic.kind === "host" ? "Host Error" : "Program Error";
    const where = [diagnostic.program, `line ${diagnostic.line}`].filter(Boolean).join(" · ");
    section.append(element("strong", heading), element("span", where, "program-diagnostic-location"));
    const message = diagnostic.message;
    section.append(element("div", message.length > 65536
      ? `${message.slice(0, 65536)}
[Display limit reached.]` : message, "error"));
    const url = diagnostic.reference?.url;
    if (url && /^https:\/\/www\.vfphelp\.com\/vfp9\/html\/[\w-]+\.htm$/.test(url)) {
      const help = element("a", `VFP Help · ${diagnostic.code}`);
      help.href = url;
      help.target = "_blank";
      help.rel = "noopener";
      help.title = diagnostic.reference.title;
      help.addEventListener("click", (event) => {
        if (native?.openDocumentation) {
          event.preventDefault();
          native.openDocumentation.postMessage(url);
        }
      });
      section.append(help);
    }
    return section;
  }

  async function sendCommand(event) {
    event.preventDefault();
    const source = commandInput.value;
    if (commandPending || !source.trim()) return;
    commandPending = true;
    commandInput.value = "";
    commandLines.push(source);
    if (commandLines.length > 120) commandLines.shift();
    commandCursor = commandLines.length;
    writeCommand(source, "submitted");
    try {
      const result = await requestJson("/api/command", {
        method: "POST",
        headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
        body: source,
      });
      writeCommand(result.output);
      if (result.diagnostic) appendCommandEntry(renderDiagnostic(result.diagnostic));
      else writeCommand(result.error, "error");
    } catch (error) {
      writeCommand(error.message, "error");
    } finally {
      commandPending = false;
    }
  }

  function selectCategory(value) {
    category = value;
    for (const button of tabs.querySelectorAll("button")) {
      button.setAttribute("aria-pressed", String(button.dataset.category === category));
    }
  }

  function status(element, message, error = false) {
    element.textContent = message;
    element.hidden = !message;
    element.classList.toggle("error", error);
  }

  function element(tag, value, className) {
    const node = document.createElement(tag);
    node.textContent = value;
    if (className) node.className = className;
    return node;
  }

  async function requestJson(url, options) {
    const response = await fetch(url, { ...options, redirect: "error" });
    if (!response.ok) {
      throw new Error((await response.text()).trim() || `Request failed (HTTP ${response.status}).`);
    }
    return response.json();
  }

  function assetQuery() {
    return new URLSearchParams({ project, asset: member.id });
  }

  function renderMembers() {
    const query = search.value.trim().toLowerCase();
    const groups = new Map();
    let visible = 0;
    for (const entry of entries) {
      if (category !== "All" && entry.category !== category) continue;
      if (query && !entry.name.toLowerCase().includes(query) &&
          !entry.kind.toLowerCase().includes(query)) continue;
      if (!groups.has(entry.kind)) groups.set(entry.kind, []);
      groups.get(entry.kind).push(entry);
      visible++;
    }

    const sections = document.createDocumentFragment();
    for (const [kind, group] of groups) {
      const section = document.createElement("details");
      const summary = element("summary", kind);
      section.open = Boolean(query) || !collapsedGroups.has(kind);
      summary.addEventListener("click", () => {
        if (query) return;
        if (section.open) collapsedGroups.add(kind);
        else collapsedGroups.delete(kind);
      });
      const list = document.createElement("ul");
      section.append(summary, list);
      for (const entry of group) {
        const row = document.createElement("li");
        const button = document.createElement("button");
        button.type = "button";
        button.className = "member-button";
        button.dataset.member = entry.id;
        button.classList.toggle("main-member", entry.main);
        if (entry === member) button.setAttribute("aria-current", "true");
        button.append(element("span", entry.name, "member-name"));
        if (!entry.available || entry.main || entry.excluded) {
          const marker = !entry.available ? "Unavailable" : entry.main ? "Main" : "Excluded";
          button.append(element("span", marker, "member-marker"));
        }
        row.append(button);
        list.append(row);
      }
      sections.append(section);
    }
    memberList.replaceChildren(sections);
    memberCount.textContent = (query || category !== "All") ? `${visible} of ${entries.length}` : entries.length;
    memberCount.hidden = false;
    status(projectStatus, visible ? "" : (query || category !== "All") ? "No matching members." : "This project has no members.");
  }

  function canRun(entry) {
    return entry?.available && (entry.view === "form" ||
      (entry.view === "source" && /\.(prg|qpr)$/i.test(entry.name)));
  }

  function updateRunButton() {
    const table = member?.available === true && member.view === "table";
    projectActions.hidden = tabs.hidden;
    runButton.hidden = table;
    runButton.disabled = running || !canRun(member);
    browseButton.hidden = !table;
    runProjectButton.hidden = tabs.hidden;
    runProjectButton.disabled = running || !canRun(mainMember());
    const modifiable = member?.available === true && member.view === "form";
    modifyButton.disabled = !modifiable;
    const location = document.getElementById("workspace-location");
    location.textContent = tabs.hidden ? "" : [projectPath.textContent, member?.name].filter(Boolean).join(" / ");
    document.getElementById("workspace-status").textContent = window.formDesigner.open
      ? (window.formDesigner.dirty ? "Form Designer · Unsaved" : "Form Designer")
      : running ? "Running…" : "Ready";
    window.refreshWorkspaceMenus?.();
    projectState?.postMessage({ open: !tabs.hidden, runnable: canRun(member) === true && !running,
      modifiable, designer: window.formDesigner.open, dirty: window.formDesigner.dirty });
  }

  function showPreview(query, signal) {
    const frame = document.createElement("iframe");
    frame.title = `Layout preview of ${member.name}`;
    frame.setAttribute("sandbox", "allow-same-origin");
    frame.addEventListener("load", function loaded() {
      if (signal.aborted) return;
      const page = frame.contentDocument;
      if (page?.URL === "about:blank") return;
      frame.removeEventListener("load", loaded);
      if (page?.contentType === "text/html") {
        preview.hidden = false;
        status(memberStatus, "");
      } else {
        const diagnostic = page?.body?.textContent.trim();
        status(memberStatus, diagnostic || "The layout preview could not be loaded.", true);
      }
    });
    frame.src = `/preview?${query}`;
    preview.replaceChildren(frame);
  }

  async function selectMember(entry) {
    memberRequest?.abort();
    member = entry;
    memberList.querySelector("[aria-current]")?.removeAttribute("aria-current");
    if (entry) {
      memberList.querySelector(`[data-member="${entry.id}"]`)?.setAttribute("aria-current", "true");
    }

    memberTitle.textContent = entry?.name ?? "Member Details";
    memberKind.textContent = entry?.kind ?? "";
    memberKind.hidden = !entry;
    memberFlags.replaceChildren();
    if (entry?.main) memberFlags.append(element("li", "Main"));
    if (entry?.excluded) memberFlags.append(element("li", "Excluded"));
    if (entry) memberFlags.append(element("li", entry.available ? "Available" : "Unavailable"));
    memberFlags.hidden = !entry;
    viewTitle.textContent = viewNames.get(entry?.view) ?? "Inspector";
    assetText.textContent = "";
    assetText.hidden = true;
    preview.replaceChildren();
    preview.hidden = true;
    updateRunButton();

    if (!entry) {
      status(memberStatus, "Select a project member to inspect it.");
      return;
    }
    if (!entry.available) {
      status(memberStatus, "This member is unavailable.");
      return;
    }

    memberRequest = new AbortController();
    const { signal } = memberRequest;
    const query = assetQuery();
    status(memberStatus, "Loading member…");
    if (entry.view === "form") {
      showPreview(query, signal);
      return;
    }
    try {
      const { text } = await requestJson(`/api/asset?${query}`, { signal });
      if (signal.aborted) return;
      assetText.textContent = text;
      assetText.hidden = !text;
      status(memberStatus, text ? "" : "This member has no content to display.");
    } catch (error) {
      if (!signal.aborted) status(memberStatus, error.message, true);
    }
  }

  async function selectProject(id) {
    projectRequest?.abort();
    project = id;
    entries = [];
    collapsedGroups.clear();
    tabs.hidden = true;
    selectCategory("All");
    search.value = "";
    search.disabled = true;
    memberList.replaceChildren();
    memberCount.hidden = true;
    projectPath.hidden = true;
    selectMember(null);
    if (id === null) {
      status(projectStatus, "Choose a project to see its members.");
      return;
    }

    projectRequest = new AbortController();
    const { signal } = projectRequest;
    status(projectStatus, "Loading project…");
    try {
      const data = await requestJson(`/api/project?${new URLSearchParams({ project: id })}`, { signal });
      if (signal.aborted) return;
      entries = data.entries;
      projectPath.textContent = data.path;
      projectPath.hidden = !data.path;
      tabs.hidden = false;
      search.disabled = !entries.length;
      renderMembers();
      selectMember(entries.find((entry) => entry.main && entry.available) ?? null);
    } catch (error) {
      if (!signal.aborted) status(projectStatus, error.message, true);
    }
  }

  function applyProjects({ projects, selected, canCreate: writable }) {
    canCreate = writable;
    picker.replaceChildren(new Option(projects.length ? "Choose a project" : "No projects open", ""));
    for (const item of projects) {
      const option = new Option(item.name, item.id);
      option.title = item.path;
      picker.add(option);
    }
    picker.disabled = !projects.length;
    if (projects.some((item) => item.id === selected)) {
      picker.value = selected;
      selectProject(selected);
    } else {
      if (!projects.length) showCommand();
      status(projectStatus, projects.length ? "Choose a project to see its members." : "No projects are open.");
    }
    window.refreshWorkspaceMenus?.();
  }

  async function loadProjects() {
    try {
      applyProjects(await requestJson("/api/projects"));
      if (canCreate && typeof window.heritageNewProjectName === "string") {
        showCreateProject(window.heritageNewProjectName);
        delete window.heritageNewProjectName;
      }
    } catch (error) {
      picker.replaceChildren(new Option("Projects unavailable", ""));
      status(projectStatus, error.message, true);
    } finally {
      window.refreshWorkspaceMenus?.();
    }
  }

  function showCreateProject(name = "") {
    projectName.value = name;
    status(createStatus, canCreate ? "The project is saved in the open workspace directory."
      : "Choose a directory to save the project.");
    chooseDirectory.hidden = !folderPicker;
    createProject.querySelector('[type="submit"]').disabled = !canCreate;
    createProject.showModal();
    (canCreate ? projectName : chooseDirectory).focus();
  }

  document.getElementById("new-project-file").addEventListener("click", () => {
    newFile.close();
    showCreateProject();
  });
  chooseDirectory.addEventListener("click", () => folderPicker?.postMessage(projectName.value));
  createProject.addEventListener("cancel", (event) => {
    if (creating) event.preventDefault();
  });
  document.getElementById("create-project-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (creating || !canCreate) return;
    creating = true;
    const controls = [...createProject.querySelectorAll("input, button")];
    for (const control of controls) control.disabled = true;
    try {
      const catalog = await requestJson("/api/project/create", {
        method: "POST", headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
        body: projectName.value,
      });
      createProject.close();
      applyProjects(catalog);
    } catch (error) {
      status(createStatus, error.message, true);
    } finally {
      creating = false;
      for (const control of controls) control.disabled = false;
      if (createProject.open) projectName.focus();
    }
  });

  function formUrl(output) {
    const url = new URL(output, window.location.href);
    const localHosts = [window.location.hostname, "localhost", "127.0.0.1", "[::1]"];
    if (!output.trim() || !["http:", "https:"].includes(url.protocol) ||
        !localHosts.includes(url.hostname) || url.username || url.password ||
        !/^\/(?:forms\/[1-9][0-9]*\/)?$/.test(url.pathname) || url.search || url.hash) {
      throw new Error("The run returned an invalid local form address.");
    }
    return url.href;
  }

  const clearEvents = document.getElementById("clear-events");
  const otherForms = document.getElementById("other-active-forms");
  let trackingRun = 0;
  let activeForms = new Set();

  function clearFormLinks() {
    outputLink.hidden = true;
    outputLink.removeAttribute("href");
    otherForms.replaceChildren();
    activeForms.clear();
    clearEvents.hidden = true;
    clearEvents.disabled = false;
  }

  function openActiveForms(urls, launchForm) {
    outputLink.hidden = !urls.length;
    if (urls.length) {
      outputLink.href = urls[0];
      outputLink.textContent = urls.length === 1 ? "Open interactive form" : formLabel(urls[0]);
    } else {
      outputLink.removeAttribute("href");
    }
    otherForms.replaceChildren();
    for (const [index, address] of urls.entries()) {
      if (index > 0) {
        const link = document.createElement("a");
        link.className = "output-link";
        link.href = address;
        link.textContent = formLabel(address);
        link.target = "_blank";
        link.rel = "noopener noreferrer";
        if (openForm) link.addEventListener("click", (event) => {
          event.preventDefault();
          openForm.postMessage(address);
        });
        otherForms.append(link);
      }
      if (launchForm && openForm && !activeForms.has(address)) openForm.postMessage(address);
    }
    activeForms = new Set(urls);
  }

  function formLabel(address) {
    const index = new URL(address).pathname.split("/")[2] ?? "1";
    return `Open form ${index}`;
  }

  function showActiveRun(result, name, launchForm) {
    const urls = (result.forms ?? [result.output]).map(formUrl);
    openActiveForms(urls, launchForm);
    outputText.textContent = result.programOutput ?? "";
    outputText.hidden = !outputText.textContent;
    clearEvents.hidden = !result.waiting;
    clearEvents.disabled = false;
    status(outputStatus, result.waiting ? `${name} is processing events.` : `${name} is ready.`);
  }

  function showRunResult(result, name) {
    outputText.textContent = result.output;
    outputText.hidden = !result.output;
    if (result.kind === "error") {
      status(outputStatus, `${name} stopped.`, true);
      outputDiagnostic.append(renderDiagnostic(result.diagnostic));
    } else if (result.kind === "failure") {
      status(outputStatus, result.message, true);
    } else {
      status(outputStatus, result.output ? `Completed ${name}.` : `Completed ${name} with no output.`);
    }
  }

  function trackForms(token, name, launchForm, revision) {
    window.setTimeout(async () => {
      if (token !== trackingRun) return;
      try {
        const result = await requestJson("/api/run/status");
        if (token !== trackingRun) return;
        if (result.kind === "active") {
          trackForms(token, name, launchForm, revision);
          return;
        }
        if (result.kind === "url") {
          if (result.revision !== revision) showActiveRun(result, name, launchForm);
          trackForms(token, name, launchForm, result.revision);
          return;
        }
        clearFormLinks();
        native?.windowControl?.postMessage("close-form");
        if (result.kind === "idle") status(outputStatus, "Form session closed.");
        else showRunResult(result, name);
      } catch (error) {
        if (token === trackingRun) status(outputStatus, error.message, true);
      }
    }, 350);
  }

  clearEvents.addEventListener("click", async () => {
    clearEvents.disabled = true;
    try {
      await requestJson("/api/run/clear-events", {
        method: "POST",
        headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
        body: "1",
      });
    } catch (error) {
      clearEvents.disabled = false;
      status(outputStatus, error.message, true);
    }
  });

  function mainMember() {
    const mains = entries.filter((entry) => entry.main);
    return mains.length === 1 ? mains[0] : null;
  }

  function runMember() {
    if (canRun(member)) run("/api/run", `${project}:${member.id}`, member.name, false);
  }

  function runProject() {
    const entry = mainMember();
    if (canRun(entry)) run("/api/project/run", String(project), entry.name, true);
  }

  async function run(endpoint, body, name, launchForm) {
    if (running) return;
    running = true;
    updateRunButton();
    const token = ++trackingRun;
    clearFormLinks();
    outputText.hidden = true;
    outputText.textContent = "";
    outputDiagnostic.replaceChildren();
    status(outputStatus, `Running ${name}…`);
    try {
      const result = await requestJson(endpoint, {
        method: "POST",
        headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
        body,
      });
      if (result.kind === "url") {
        native?.windowControl?.postMessage("close-form");
        showActiveRun(result, name, launchForm);
        trackForms(token, name, launchForm, result.revision);
      } else {
        showRunResult(result, name);
      }
    } catch (error) {
      status(outputStatus, `${name}: ${error.message}`, true);
    } finally {
      running = false;
      updateRunButton();
    }
  }

  function modifyMember() {
    if (!modifyButton.disabled) window.formDesigner.show(project, member, updateRunButton, () => selectMember(member));
  }

  const windowControl = window.webkit?.messageHandlers?.windowControl;
  if (windowControl) {
    document.body.classList.add("desktop");
    const chrome = document.getElementById("window-chrome");
    chrome.hidden = false;
    chrome.addEventListener("click", (event) => {
      const button = event.target.closest("[data-window]");
      if (button) windowControl.postMessage(button.dataset.window);
    });
  }
  window.projectFormClosed = (address) => {
    if (outputLink.href === address) {
      outputLink.hidden = true;
      outputLink.removeAttribute("href");
    }
    for (const link of otherForms.querySelectorAll("a")) {
      if (link.href === address) link.remove();
    }
  };
  const openForm = window.webkit?.messageHandlers?.openForm;
  if (openForm) {
    outputLink.textContent = "Open interactive form";
    outputLink.addEventListener("click", (event) => {
      event.preventDefault();
      openForm.postMessage(formUrl(outputLink.href));
    });
  }
  const openProject = window.webkit?.messageHandlers?.openProject;
  picker.addEventListener("change", () => selectProject(picker.value === "" ? null : Number(picker.value)));
  search.addEventListener("input", renderMembers);
  memberList.addEventListener("click", (event) => {
    const button = event.target.closest("[data-member]");
    if (!button) return;
    const entry = entries.find(({ id }) => id === Number(button.dataset.member));
    if (entry && entry !== member) selectMember(entry);
  });
  runButton.addEventListener("click", runMember);
  runProjectButton.addEventListener("click", runProject);
  modifyButton.addEventListener("click", modifyMember);
  browseButton.addEventListener("click", () => showBrowse());
  tabs.addEventListener("click", (event) => {
    const button = event.target.closest("button[data-category]");
    if (!button) return;
    selectCategory(button.dataset.category);
    renderMembers();
    if (category !== "All" && member?.category !== category) selectMember(null);
  });
  commandInput.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      hideCommand();
    } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      event.preventDefault();
      const step = event.key === "ArrowUp" ? -1 : 1;
      commandCursor = Math.max(0, Math.min(commandLines.length, commandCursor + step));
      commandInput.value = commandLines[commandCursor] ?? "";
    }
  });
  document.getElementById("hide-command").addEventListener("click", hideCommand);
  document.getElementById("command-form").addEventListener("submit", sendCommand);
  async function showBrowse(start = 0) {
    if (member?.view !== "table" || !member.available) return;
    const owner = member;
    browseRequest?.abort();
    browseRequest = new AbortController();
    const { signal } = browseRequest;
    if (!browseWindow.open) {
      browseTitle.textContent = `Browse — ${member.name}`;
      browseTable.replaceChildren();
      browseWindow.showModal();
    }
    browsePrevious.disabled = true;
    browseNext.disabled = true;
    status(browseStatus, "Loading records…");
    try {
      const data = await requestJson(`/api/browse?${assetQuery()}&start=${start}`, { signal });
      if (signal.aborted || member !== owner) return;
      const [header, ...records] = data.text.slice(0, -1).split("\n").map((line) => line.split("\t"));
      const head = document.createElement("thead");
      const headings = head.insertRow();
      for (const field of header) {
        const cell = element("th", field);
        cell.scope = "col";
        headings.append(cell);
      }
      const body = document.createElement("tbody");
      for (const [record, deleted, ...values] of records) {
        const row = body.insertRow();
        row.dataset.deleted = deleted;
        row.append(element("td", record), element("td", deleted === "true" ? "*" : ""));
        for (const value of values) row.append(element("td", value === "N" ? ".NULL." : value.slice(1)));
      }
      browseTable.replaceChildren(head, body);
      browseStart = data.start;
      browsePrevious.disabled = browseStart === 0;
      browseNext.disabled = browseStart + data.pageSize >= data.total;
      status(browseStatus, data.total
        ? `${browseStart + 1}–${Math.min(browseStart + data.pageSize, data.total)} of ${data.total} records · Read-only`
        : "No records");
      browsePrevious.dataset.start = Math.max(0, browseStart - data.pageSize);
      browseNext.dataset.start = browseStart + data.pageSize;
    } catch (error) {
      if (!signal.aborted) status(browseStatus, error.message, true);
    }
  }

  function showDo() {
    doPicker.replaceChildren(...entries.filter(canRun).map((entry) => new Option(entry.name, entry.id)));
    if (!doPicker.options.length) return;
    if (canRun(member)) doPicker.value = member.id;
    doWindow.showModal();
    doPicker.focus();
  }

  const native = window.webkit?.messageHandlers;
  function closeProject() {
    picker.value = "";
    selectProject(null);
  }

  function closeActive() {
    if (window.formDesigner.open) window.formDesigner.close();
    else if (!commandWindow.hidden) hideCommand();
    else closeProject();
  }

  async function closeAll() {
    if (window.formDesigner.open) {
      window.formDesigner.close();
      if (window.formDesigner.open) return;
    }
    hideCommand();
    closeProject();
    trackingRun++;
    clearFormLinks();
    outputText.hidden = true;
    outputText.textContent = "";
    outputDiagnostic.replaceChildren();
    status(outputStatus, "No run output yet.");
    native?.windowControl?.postMessage("close-form");
    try {
      await requestJson("/api/form/close", {
        method: "POST",
        headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
        body: "1",
      });
    } catch (error) {
      status(outputStatus, error.message, true);
    }
  }

  function openWorkspace() {
    if (openProject) openProject.postMessage("open");
    else {
      picker.focus();
      if ("showPicker" in picker) {
        try { picker.showPicker(); } catch { /* keyboard focus remains available */ }
      }
    }
  }

  function showMemberEditor(action) {
    const titles = { add: "Add File", remove: "Remove File", main: "Set Main",
      include: "Include", exclude: "Exclude" };
    const adding = action === "add";
    memberEdit = { action, project, member };
    document.getElementById("project-member-edit-title").textContent = titles[action];
    memberFile.value = "";
    memberPathLabel.hidden = !adding;
    memberFile.required = adding;
    status(memberEditStatus, adding ? "Enter a path relative to the project directory."
      : action === "remove" ? `Remove ${member.name} from the project. The source file stays on disk.`
      : member.name);
    memberEditor.showModal();
    (adding ? memberFile : memberEditor.querySelector('[type="submit"]')).focus();
  }

  memberEditor.addEventListener("cancel", (event) => {
    if (editingMember) event.preventDefault();
  });
  document.getElementById("project-member-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (editingMember) return;
    editingMember = true;
    const { action, project: id, member: entry } = memberEdit;
    const payload = [id, action, ...(action === "add" ? [memberFile.value] : [entry.id, entry.name])];
    const controls = [...memberEditor.querySelectorAll("input, button")];
    for (const control of controls) control.disabled = true;
    try {
      await requestJson("/api/project/edit", {
        method: "POST", headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
        body: payload.join("\n"),
      });
      memberEditor.close();
      await selectProject(id);
    } catch (error) {
      status(memberEditStatus, error.message, true);
    } finally {
      editingMember = false;
      for (const control of controls) control.disabled = false;
    }
  });

  async function showBuildPlan() {
    buildOutput.replaceChildren();
    status(buildStatus, "Reading project members…");
    buildPlan.showModal();
    try {
      const { members, issues } = await requestJson(`/api/project/build-plan?${new URLSearchParams({ project })}`);
      status(buildStatus, issues.length ? "Project issues" : "Explicit project members are ready for review.");
      const list = document.createElement("ul");
      for (const issue of issues) {
        const row = document.createElement("li");
        row.textContent = issue;
        list.append(row);
      }
      if (issues.length) buildOutput.append(list);
      const table = document.createElement("table");
      const header = table.createTHead().insertRow();
      for (const label of ["Member", "State"]) {
        const cell = document.createElement("th");
        cell.scope = "col";
        cell.textContent = label;
        header.append(cell);
      }
      const body = table.createTBody();
      for (const member of members) {
        const row = body.insertRow();
        row.insertCell().textContent = member.name;
        row.insertCell().textContent = member.main ? `${member.state} · Main` : member.state;
      }
      buildOutput.append(table);
    } catch (error) {
      status(buildStatus, error.message, true);
    }
  }

  const programActions = {
    new() { newFile.showModal(); },
    "project-add"() { showMemberEditor("add"); },
    "project-remove"() { showMemberEditor("remove"); },
    "project-main"() { showMemberEditor("main"); },
    "project-include"() { showMemberEditor("include"); },
    "project-exclude"() { showMemberEditor("exclude"); },
    "project-plan": showBuildPlan,
    open: openWorkspace, close: closeActive, "close-all": closeAll,
    save() { window.formDesigner.save(); },
    revert() { if (window.confirm("Discard unsaved form changes?")) window.formDesigner.discard(); },
    exit() { native?.windowControl?.postMessage("quit"); },
    toolbars() { window.workspaceWindows.showToolbars(); },
    do: showDo, command: showCommand, project: showProject, modify: modifyMember,
    run: runMember, "run-project": runProject, browse: () => showBrowse(),
    "run-form"() { window.formDesigner.close(); if (!window.formDesigner.open) runMember(); },
    properties() { window.formDesigner.properties(); },
  };

  window.menuWorkspace = {
    state() {
      return {
        project: !tabs.hidden,
        hasMember: member !== null,
        canSetMain: Boolean(member?.available && /\.(prg|scx)$/i.test(member.name) && !member.main),
        memberExcluded: Boolean(member?.excluded),
        canExclude: Boolean(member && !member.excluded && !member.main),
        designer: window.formDesigner.open,
        format: window.formDesigner.open || member?.view === "source",
        dirty: window.formDesigner.dirty,
        table: member?.available === true && member.view === "table",
        browse: browseWindow.open,
        runnableProject: canRun(mainMember()) === true && !running,
        runnable: canRun(member) === true && !running,
        modifiable: !modifyButton.disabled,
        busy: running,
        active: project !== null || !commandWindow.hidden || window.formDesigner.open,
        hasPrograms: entries.some(canRun),
        canOpen: !window.formDesigner.open && (Boolean(openProject) || !picker.disabled),
        canCreate: canCreate || Boolean(folderPicker),
        desktop: Boolean(windowControl),
      };
    },
    activate(name) { programActions[name]?.(); },
  };

  for (const button of document.querySelectorAll("[data-dialog-close]")) {
    button.addEventListener("click", () => button.closest("dialog").close());
  }
  browseWindow.addEventListener("close", () => browseRequest?.abort());
  for (const button of [browsePrevious, browseNext]) {
    button.addEventListener("click", () => showBrowse(Number(button.dataset.start)));
  }
  document.getElementById("do-run").addEventListener("click", () => {
    const chosen = entries.find((entry) => entry.id === Number(doPicker.value));
    if (!chosen || !canRun(chosen)) return;
    doWindow.close();
    selectMember(chosen);
    runMember();
  });
  loadProjects();
})();
