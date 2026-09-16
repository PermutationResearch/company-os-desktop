import type { ReactNode } from "react";

export const palette = { panel: "#171915", raised: "#20231d", line: "#30352c", text: "#f0f2e9", muted: "#a5ab9c", accent: "#b6f36b", warm: "#f3bd72" };
export function Button({ children, onClick, disabled = false, primary = false, testId }: { children: ReactNode; onClick(): void; disabled?: boolean; primary?: boolean; testId?: string }) {
  return <div testId={testId} tabIndex={disabled ? -1 : 0} onClick={() => { if (!disabled) onClick(); }} onKeyDown={(event) => { if (!disabled && (event.key === "enter" || event.key === "space")) onClick(); }} style={{ padding: 12, paddingLeft: 16, paddingRight: 16, borderRadius: 10, flexShrink: 0, opacity: disabled ? 0.5 : 1, cursor: disabled ? "default" : "pointer", backgroundColor: primary ? palette.accent : palette.raised, hover: disabled ? undefined : { backgroundColor: primary ? "#c9ff84" : "#30352c" } }}><text style={{ fontSize: 13, fontWeight: 600, color: primary ? "#17200e" : palette.text }}>{children}</text></div>;
}
export function Copy({ children, muted = false }: { children: ReactNode; muted?: boolean }) {
  return <text style={{ color: muted ? palette.muted : palette.text, fontSize: 14, lineHeight: 21 }}>{children}</text>;
}
