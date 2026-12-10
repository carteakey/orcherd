// Enhances scrollable tables for keyboard users and renders Mermaid diagrams in sync with the active mdBook theme.
(async () => {
  for (const wrapper of document.querySelectorAll(".table-wrapper")) {
    if (!wrapper.hasAttribute("tabindex")) wrapper.setAttribute("tabindex", "0");
    if (!wrapper.hasAttribute("role")) wrapper.setAttribute("role", "region");
    if (!wrapper.hasAttribute("aria-label")) {
      const heading = wrapper.previousElementSibling?.textContent?.trim();
      wrapper.setAttribute("aria-label", heading ? `${heading} table` : "Data table");
    }
    const cols = wrapper.querySelectorAll("thead th").length;
    if (cols >= 5) wrapper.classList.add("comparison-table");
  }

  const blocks = document.querySelectorAll("code.language-mermaid");
  if (!blocks.length) return;

  const containers = [];
  for (const code of blocks) {
    const div = document.createElement("div");
    div.className = "mermaid";
    div.dataset.mermaidSrc = code.textContent || "";
    code.closest("pre").replaceWith(div);
    containers.push(div);
  }

  const { default: mermaid } = await import(
    "https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.esm.min.mjs"
  );

  const isDark = () =>
    ["navy", "coal", "ayu"].some((t) => document.documentElement.classList.contains(t));

  let lastDark = null;
  let seq = 0;

  async function renderAll() {
    const dark = isDark();
    if (dark === lastDark) return;
    lastDark = dark;

    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      theme: "base",
      themeVariables: dark
        ? {
            background: "#1f1b35",
            primaryColor: "#282246",
            primaryTextColor: "#f5f1e8",
            primaryBorderColor: "#7cf0b0",
            lineColor: "#a6a1bd",
            secondaryColor: "#17142a",
            tertiaryColor: "#17142a",
            clusterBkg: "#17142a",
            clusterBorder: "#4e4675",
            edgeLabelBackground: "#1f1b35",
            fontFamily: "inherit",
          }
        : {
            background: "#ffffff",
            primaryColor: "#f5f1e8",
            primaryTextColor: "#17142a",
            primaryBorderColor: "#1f8a55",
            lineColor: "#5a556e",
            secondaryColor: "#fbfaf6",
            tertiaryColor: "#fbfaf6",
            clusterBkg: "#fbfaf6",
            clusterBorder: "#c8c2b4",
            edgeLabelBackground: "#ffffff",
            fontFamily: "inherit",
          },
    });

    for (const div of containers) {
      const id = `orcherd-mermaid-${++seq}`;
      const { svg } = await mermaid.render(id, div.dataset.mermaidSrc);
      div.innerHTML = svg;
    }
  }

  await renderAll();

  new MutationObserver(() => {
    renderAll();
  }).observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
})();
