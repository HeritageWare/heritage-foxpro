// Browser-to-host transport. Form values and navigation are computed by Rust.
(() => {
  let pending = false;

  async function dispatch(source, action) {
    if (pending) return;
    pending = true;
    const current = source.closest("main");
    current.setAttribute("aria-busy", "true");
    current.inert = true;
    const error = document.getElementById("event-error");
    error.hidden = true;

    try {
      const response = await fetch("/event", {
        method: "POST",
        headers: { "X-HeritageWare-Event": "1" },
        body: action,
        redirect: "error",
      });
      const content = await response.text();
      if (!response.ok) throw new Error(content);
      const updated = new DOMParser().parseFromString(content, "text/html").querySelector("main");
      if (!updated) throw new Error("The form response did not include its updated state.");
      current.replaceWith(updated);
      if (updated.hasAttribute("data-form-closed")) {
        window.webkit?.messageHandlers?.formClosed?.postMessage("closed");
        return;
      }
      const replacement = Array.from(updated.querySelectorAll("[data-form-select], [data-move], [data-form-click]"))
        .find((element) => source.dataset.move
          ? element.dataset.move === source.dataset.move
          : element.dataset.vfpName === source.dataset.vfpName);
      if (replacement && !replacement.disabled) replacement.focus();
    } catch (failure) {
      if (source instanceof HTMLSelectElement) {
        source.selectedIndex = Array.from(source.options).findIndex((option) => option.defaultSelected);
      }
      error.textContent = failure instanceof Error ? failure.message : "Form action failed.";
      error.hidden = false;
    } finally {
      current.inert = false;
      current.removeAttribute("aria-busy");
      pending = false;
    }
  }

  document.addEventListener("change", (event) => {
    const select = event.target.closest("select[data-form-select]");
    if (select) dispatch(select, `select:${select.dataset.vfpName}:${select.selectedIndex + 1}`);
  });
  document.addEventListener("click", (event) => {
    const button = event.target.closest("button[data-move], button[data-form-click]");
    if (!button || button.disabled) return;
    dispatch(button, button.dataset.move ? `move:${button.dataset.move}` : `click:${button.dataset.vfpName}`);
  });
})();
