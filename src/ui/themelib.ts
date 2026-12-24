type Tone = "light" | "dark";

const TEXT: Record<Tone, string> = { light: "#1d1d20", dark: "#e7e7e9" };
const SHADOW: Record<Tone, string> = { light: "rgba(0, 0, 0, 0.18)", dark: "rgba(0, 0, 0, 0.5)" };

/** Relative luminance of a #rrggbb color, 0 (black) to 1 (white). */
function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** A light surface gets dark text. Around 0.25 both kinds of text read about equally well. */
export const toneOf = (hex: string): Tone => (luminance(hex) > 0.25 ? "light" : "dark");

const mix = (a: string, percent: number, b: string) => `color-mix(in srgb, ${a} ${percent}%, ${b})`;

/**
 * CSS variables for a custom background and secondary color ("" keeps the
 * theme's). `mixed` means the two need opposite text: the styles then give
 * everything on the secondary color its own set, starting from `--panel-text`.
 */
export function customColors(bg: string, panel: string, theme: { bg: string; panel: string }): { vars: Record<string, string>; mixed: boolean } {
  if (!bg && !panel) return { vars: {}, mixed: false };
  const tone = toneOf(bg || theme.bg);
  const panelTone = toneOf(panel || theme.panel);
  const mixed = tone !== panelTone;
  const base = mixed ? "var(--bg)" : "var(--panel)";
  return {
    mixed,
    vars: {
      ...(bg && { "--bg": bg, "--input-bg": mix(bg, 85, "black") }),
      ...(panel && { "--panel": panel }),
      ...((panel || mixed) && { "--panel-2": mix(base, 92, "var(--text)") }),
      "--border": mix(base, 84, "var(--text)"),
      "--text": TEXT[tone],
      "--muted": mix("var(--text)", 70, "var(--bg)"),
      "--mark-empty": mix("var(--text)", 28, "var(--bg)"),
      "--row-alt": mix("var(--text)", 2.4, "transparent"),
      "--hover": mix("var(--text)", 6, "transparent"),
      "--shadow": SHADOW[tone],
      "color-scheme": tone,
      ...(mixed && { "--panel-text": TEXT[panelTone], "--panel-shadow": SHADOW[panelTone], "--panel-scheme": panelTone }),
    },
  };
}
