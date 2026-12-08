// A cookie the loading screen reads before any JavaScript runs (the boot
// script in routes/__root.tsx): set while this browser is signed in, so it
// draws the dashboard's frame, and cleared when it isn't, so it draws the
// sign-in page. It holds nothing secret. The HttpOnly session cookie decides.

export const SESSION_HINT = "pyo_session_hint";

/** Signed in: the next load draws the dashboard's frame. */
export function setSessionHint() {
  if (typeof document === "undefined") return;
  const secure = location.protocol === "https:" ? "; Secure" : "";
  document.cookie = `${SESSION_HINT}=1; Path=/; Max-Age=${60 * 60 * 24 * 30}; SameSite=Lax${secure}`;
}

/** Signed out, or the session is gone: the next load draws the sign-in page. */
export function clearSessionHint() {
  if (typeof document === "undefined") return;
  document.cookie = `${SESSION_HINT}=; Path=/; Max-Age=0; SameSite=Lax`;
}
