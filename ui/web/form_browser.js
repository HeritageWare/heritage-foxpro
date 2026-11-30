// Browser-to-host transport. Form values and navigation are computed by Rust.
(() => {
  const focusSelector = "[data-form-select], [data-move], [data-form-click], [data-form-input], [data-form-close]";
  const textEditor = "input[type=text], textarea";
  let pending = Promise.resolve();
  let pointerReleased = Promise.resolve();
  let releasePointer;

  function notifyParentMeta() {
    if (window.self === window.top) return;
    document.body.classList.add("is-embedded");
    const client = document.querySelector("main.window > .client");
    if (!client) return;
    const title = document.getElementById("form-title")?.textContent || document.title;
    const { width, height } = client.getBoundingClientRect();
    window.parent.postMessage({ type: "heritage-form-meta", title, width, height }, "*");
  }

  // Blurring an editor can send its change before the same pointer gesture clicks a button.
  document.addEventListener("pointerdown", (event) => {
    if (event.isPrimary && !releasePointer) {
      pointerReleased = new Promise((resolve) => { releasePointer = resolve; });
    }
  });
  function finishPointer() {
    if (releasePointer) setTimeout(releasePointer, 0);
    releasePointer = undefined;
  }
  document.addEventListener("pointerup", (event) => { if (event.isPrimary) finishPointer(); });
  document.addEventListener("pointercancel", (event) => { if (event.isPrimary) finishPointer(); });
  document.addEventListener("pointerout", (event) => {
    if (event.isPrimary && !event.relatedTarget) finishPointer();
  });
  window.addEventListener("blur", finishPointer);

  function matchingControl(root, source) {
    return Array.from(root.querySelectorAll(focusSelector)).find((element) => {
      if (source.dataset.move) return element.dataset.move === source.dataset.move;
      if (source.hasAttribute("data-form-close")) return element.hasAttribute("data-form-close");
      if (source.dataset.vfpName) return element.dataset.vfpName === source.dataset.vfpName;
      return source.id && element.id === source.id;
    });
  }

  function dispatch(source, action) {
    const submittedValue = source.value;
    pending = pending.then(() => send(source, action, submittedValue));
  }

  async function send(source, action, submittedValue) {
    const current = document.querySelector("main");
    if (!current || current.hasAttribute("data-form-closed")) return;
    current.setAttribute("aria-busy", "true");
    const error = current.querySelector("#event-error");
    error.hidden = true;

    try {
      const response = await fetch("event", {
        method: "POST",
        headers: { "X-HeritageWare-Event": "1" },
        body: action,
        redirect: "error",
      });
      const content = await response.text();
      if (!response.ok) throw new Error(content);
      const updated = new DOMParser().parseFromString(content, "text/html").querySelector("main");
      if (!updated) throw new Error("The form response did not include its updated state.");
      await pointerReleased;
      const focused = document.activeElement?.closest(focusSelector);
      const preserveDraft = focused?.matches(textEditor) && focused.value !== focused.defaultValue
        && (focused !== matchingControl(current, source) || focused.value !== submittedValue);
      current.replaceWith(updated);
      notifyParentMeta();
      if (updated.hasAttribute("data-form-closed")) {
        window.webkit?.messageHandlers?.formClosed?.postMessage("closed");
        window.parent?.postMessage({ type: "heritage-form-closed" }, "*");
        return;
      }
      const restoreFocus = source.matches("main, [data-form-input], [data-form-select]") || preserveDraft;
      const replacement = matchingControl(updated, restoreFocus ? focused ?? source : source);
      if (replacement && !replacement.disabled) {
        replacement.focus();
        if (preserveDraft && replacement.matches(textEditor) && !replacement.readOnly) {
          replacement.value = focused.value;
          replacement.setSelectionRange(focused.selectionStart, focused.selectionEnd);
        }
      }
    } catch (failure) {
      const control = matchingControl(current, source);
      if (control instanceof HTMLSelectElement) {
        control.selectedIndex = Array.from(control.options).findIndex((option) => option.defaultSelected);
      } else if (control?.type === "radio") {
        for (const radio of current.querySelectorAll("input[type=radio]")) {
          if (radio.name === control.name) radio.checked = radio.defaultChecked;
        }
      } else if (control?.type === "checkbox") {
        control.checked = control.defaultChecked;
      } else if (control?.type === "number") {
        control.value = control.defaultValue;
      }
      error.textContent = failure instanceof Error ? failure.message : "Form action failed.";
      error.hidden = false;
    } finally {
      current.removeAttribute("aria-busy");
    }
  }

  window.addEventListener("message", (event) => {
    if (window.self === window.top || event.source !== window.parent
        || event.data?.type !== "heritage-form-request-close") return;
    const main = document.querySelector("main.window");
    if (main) dispatch(main, "close");
  });

  document.addEventListener("change", (event) => {
    const select = event.target.closest("select[data-form-select]");
    if (select && !select.disabled) {
      dispatch(select, `select:${select.dataset.vfpName}:${select.selectedIndex + 1}`);
      return;
    }
    const input = event.target.closest("input[data-form-input], textarea[data-form-input]");
    if (!input || input.disabled || input.readOnly || !input.validity.valid) return;
    const name = input.dataset.vfpName;
    switch (input.type) {
      case "checkbox":
        dispatch(input, `input:${name}:${input.checked ? ".T." : ".F."}`);
        break;
      case "radio":
        dispatch(input, `input:${name}:.T.`);
        break;
      case "number":
        dispatch(input, `input:${name}:${input.value}`);
        break;
      default:
        dispatch(input, `text:${name}:${input.value}`);
    }
  });
  document.addEventListener("click", (event) => {
    const button = event.target.closest("button[data-move], button[data-form-click], button[data-form-close]");
    if (!button || button.disabled) return;
    if (button.hasAttribute("data-form-close")) dispatch(button, "close");
    else if (button.dataset.move) dispatch(button, `move:${button.dataset.move}`);
    else dispatch(button, `click:${button.dataset.vfpName}`);
  });
  notifyParentMeta();
})();
