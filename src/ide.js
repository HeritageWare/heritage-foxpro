(() => {
  "use strict";

  const picker = document.getElementById("project-picker");
  const openButton = document.getElementById("open-project");
  const projectPath = document.getElementById("project-path");
  const projectStatus = document.getElementById("project-status");
  const tabs = document.getElementById("project-tabs");
  const commandWindow = document.getElementById("command-window");
  const commandInput = document.getElementById("command-input");
  const commandHistory = document.getElementById("command-history");
  const projectState = window.webkit?.messageHandlers?.projectState;
  const search = document.getElementById("member-search");
  const memberList = document.getElementById("member-list");
  const memberCount = document.getElementById("member-count");
  const memberTitle = document.getElementById("member-title");
  const memberKind = document.getElementById("member-kind");
  const memberFlags = document.getElementById("member-flags");
  const memberStatus = document.getElementById("member-status");
  const viewTitle = document.getElementById("view-title");
  const assetText = document.getElementById("asset-text");
  const preview = document.getElementById("form-preview");
  const modifyButton = document.getElementById("modify-member");
  const runButton = document.getElementById("run-member");
  const outputStatus = document.getElementById("output-status");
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
  const commandLines = [];
  let commandCursor = 0;
  let commandPending = false;

  function showCommand() {
    commandWindow.hidden = false;
    commandInput.focus();
  }

  function hideCommand() {
    commandWindow.hidden = true;
    document.getElementById("show-command").focus();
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
    commandHistory.append(element("pre", visible, className));
    while (commandHistory.childElementCount > 120) commandHistory.firstElementChild.remove();
    commandHistory.scrollTop = commandHistory.scrollHeight;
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
      writeCommand(result.error, "error");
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
      const section = document.createElement("section");
      const list = document.createElement("ul");
      section.append(element("h3", kind), list);
      for (const entry of group) {
        const row = document.createElement("li");
        const button = document.createElement("button");
        button.type = "button";
        button.className = "member-button";
        button.dataset.member = entry.id;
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
    runButton.hidden = !canRun(member);
    runButton.disabled = running;
    const modifiable = member?.available === true && member.view === "form";
    modifyButton.hidden = !modifiable;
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

  async function loadProjects() {
    try {
      const { projects, selected } = await requestJson("/api/projects");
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
    } catch (error) {
      picker.replaceChildren(new Option("Projects unavailable", ""));
      status(projectStatus, error.message, true);
    }
  }

  function formUrl(output) {
    const url = new URL(output, window.location.href);
    const localHosts = [window.location.hostname, "localhost", "127.0.0.1", "[::1]"];
    if (!output.trim() || !["http:", "https:"].includes(url.protocol) ||
        !localHosts.includes(url.hostname) || url.username || url.password) {
      throw new Error("The run returned an invalid local form address.");
    }
    return url.href;
  }

  async function runMember() {
    if (running || !canRun(member)) return;
    const name = member.name;
    running = true;
    updateRunButton();
    outputLink.hidden = true;
    outputLink.removeAttribute("href");
    outputText.hidden = true;
    outputText.textContent = "";
    status(outputStatus, `Running ${name}…`);
    try {
      const result = await requestJson("/api/run", {
        method: "POST",
        headers: { "Content-Type": "text/plain", "X-HeritageWare-Event": "1" },
        body: `${project}:${member.id}`,
      });
      if (result.kind === "url") {
        outputLink.href = formUrl(result.output);
        outputLink.hidden = false;
        status(outputStatus, `${name} is ready.`);
      } else {
        outputText.textContent = result.output;
        outputText.hidden = !result.output;
        status(outputStatus, result.output ? `Completed ${name}.` : `Completed ${name} with no output.`);
      }
    } catch (error) {
      status(outputStatus, `${name}: ${error.message}`, true);
    } finally {
      running = false;
      updateRunButton();
    }
  }

  function modifyMember() {
    if (!modifyButton.hidden) window.formDesigner.show(project, member, updateRunButton, () => selectMember(member));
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
  const openForm = window.webkit?.messageHandlers?.openForm;
  if (openForm) {
    outputLink.textContent = "Open interactive form";
    outputLink.addEventListener("click", (event) => {
      event.preventDefault();
      openForm.postMessage(formUrl(outputLink.href));
    });
  }
  const openProject = window.webkit?.messageHandlers?.openProject;
  if (openProject) {
    openButton.hidden = false;
    openButton.addEventListener("click", () => openProject.postMessage("open"));
  }
  picker.addEventListener("change", () => selectProject(picker.value === "" ? null : Number(picker.value)));
  search.addEventListener("input", renderMembers);
  memberList.addEventListener("click", (event) => {
    const button = event.target.closest("[data-member]");
    if (!button) return;
    const entry = entries.find(({ id }) => id === Number(button.dataset.member));
    if (entry && entry !== member) selectMember(entry);
  });
  runButton.addEventListener("click", runMember);
  modifyButton.addEventListener("click", modifyMember);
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
  document.getElementById("show-command").addEventListener("click", showCommand);
  document.getElementById("hide-command").addEventListener("click", hideCommand);
  document.getElementById("command-form").addEventListener("submit", sendCommand);
  window.foxproMenu = {
    showCommand, showProject, runMember, modifyMember,
    saveForm() { window.formDesigner.save(); },
    closeProject() {
      if (window.formDesigner.open) window.formDesigner.close();
      else { picker.value = ""; selectProject(null); }
    },
  };
  loadProjects();
})();
