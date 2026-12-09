// Renders ```mermaid blocks with Mermaid from a CDN, in the site's light or dark theme.
(async () => {
  const blocks = document.querySelectorAll("code.language-mermaid");
  if (!blocks.length) return;
  const { default: mermaid } = await import("https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.esm.min.mjs");
  const dark = ["navy", "coal", "ayu"].some((t) => document.documentElement.classList.contains(t));
  mermaid.initialize({ startOnLoad: false, theme: dark ? "dark" : "neutral", securityLevel: "strict" });
  for (const code of blocks) {
    const div = document.createElement("div");
    div.className = "mermaid";
    div.textContent = code.textContent;
    code.closest("pre").replaceWith(div);
  }
  await mermaid.run({ querySelector: ".mermaid" });
})();
