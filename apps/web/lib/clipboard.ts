/**
 * Universal clipboard copy helper.
 *
 * Works in both secure (HTTPS / localhost via `navigator.clipboard`)
 * and non-secure contexts (e.g. VPS accessed directly over HTTP IP `http://129.121.135.39:3000/`)
 * via reliable fallback to `document.execCommand("copy")`.
 */
export async function copyToClipboard(text: string): Promise<boolean> {
  if (!text) return false;

  // 1. Try modern navigator.clipboard (available in secure contexts: HTTPS & localhost)
  if (
    typeof navigator !== "undefined" &&
    navigator.clipboard &&
    typeof navigator.clipboard.writeText === "function"
  ) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // If permission denied or blocked, fall through to textarea fallback
    }
  }

  // 2. Fallback for non-secure HTTP contexts (e.g. VPS direct IP addresses)
  if (typeof document !== "undefined") {
    try {
      const textarea = document.createElement("textarea");
      textarea.value = text;
      // Ensure element is off-screen and invisible
      textarea.style.position = "fixed";
      textarea.style.top = "0";
      textarea.style.left = "-9999px";
      textarea.style.width = "2em";
      textarea.style.height = "2em";
      textarea.style.padding = "0";
      textarea.style.border = "none";
      textarea.style.outline = "none";
      textarea.style.boxShadow = "none";
      textarea.style.background = "transparent";
      textarea.setAttribute("readonly", "");

      document.body.appendChild(textarea);
      textarea.focus();
      textarea.select();
      textarea.setSelectionRange(0, textarea.value.length);

      const success = document.execCommand("copy");
      document.body.removeChild(textarea);
      if (success) return true;
    } catch (err) {
      console.warn("execCommand fallback copy failed:", err);
    }
  }

  return false;
}
