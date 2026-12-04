// One message at the end of a run, when PYO_E2E_TELEGRAM_TOKEN and
// PYO_E2E_TELEGRAM_CHAT are set. Neither is ever printed.

import { addSecret } from "./secrets";

export async function notify(text: string, env: Record<string, string | undefined> = process.env): Promise<string | null> {
  const token = env.PYO_E2E_TELEGRAM_TOKEN?.trim();
  const chat = env.PYO_E2E_TELEGRAM_CHAT?.trim();
  if (!token || !chat) return null;
  addSecret(token);
  addSecret(chat);
  try {
    const res = await fetch(`https://api.telegram.org/bot${token}/sendMessage`, {
      method: "POST",
      body: new URLSearchParams({ chat_id: chat, text }),
      signal: AbortSignal.timeout(20_000),
    });
    return res.ok ? "Sent the result to Telegram." : `Telegram refused the message (${res.status}).`;
  } catch {
    return "Couldn't reach Telegram.";
  }
}
