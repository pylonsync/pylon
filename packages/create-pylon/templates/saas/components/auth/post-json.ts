/**
 * POST JSON to a built-in auth route and return the JSON answer. Throws the
 * server's error message when the status is not 2xx.
 */
export async function postJson<T = Record<string, unknown>>(path: string, body: unknown): Promise<T> {
  const res = await fetch(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    credentials: "include",
    body: JSON.stringify(body),
  });
  const data = (await res.json().catch(() => ({}))) as T & { error?: { code?: string; message?: string } };
  if (!res.ok) throw new Error(data.error?.message ?? `The request failed (${res.status}).`);
  return data;
}
