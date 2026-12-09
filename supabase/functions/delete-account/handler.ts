// Account deletion. The caller proves who they are with their own access token; the service-role client (injected by Supabase into the
// function's environment, never present in the app or this repository) deletes exactly that user. Foreign keys cascade every row.
//
// A valid access token alone is not enough, because one can be stolen or refreshed for as long as the refresh token lives: the account must
// have been signed in to within the last RECENT_SIGN_IN_MS (a password, code or OAuth sign-in sets `last_sign_in_at`; refreshing a token does
// not), and the request must repeat the account's email, as the app asks the user to type it.

export interface AdminUser {
  id: string;
  email?: string | null;
  last_sign_in_at?: string | null;
}

export interface Admin {
  getUser(token: string): Promise<AdminUser | null>;
  deleteUser(id: string): Promise<string | null>; // error message or null
}

/** How recent the sign-in must be. */
export const RECENT_SIGN_IN_MS = 10 * 60 * 1000;
/** Tolerated clock difference between this function and the auth server when the sign-in looks to be in the future. */
const CLOCK_SKEW_MS = 60 * 1000;

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", "cache-control": "no-store" } });

export function signedInRecently(lastSignInAt: string | null | undefined, now: number): boolean {
  if (!lastSignInAt) return false;
  const at = Date.parse(lastSignInAt);
  if (Number.isNaN(at)) return false;
  const age = now - at;
  return age >= -CLOCK_SKEW_MS && age <= RECENT_SIGN_IN_MS;
}

export function sameEmail(given: unknown, account: string | null | undefined): boolean {
  if (typeof given !== "string" || !account) return false;
  return given.trim().toLowerCase() === account.trim().toLowerCase();
}

export function makeHandler(admin: Admin, now: () => number = Date.now) {
  return async (req: Request): Promise<Response> => {
    if (req.method !== "POST") return json(405, { error: "method not allowed" });
    const token = (req.headers.get("authorization") ?? "").replace(/^Bearer\s+/i, "").trim();
    if (!token) return json(401, { error: "missing token" });
    const body = await req.json().catch(() => ({}));
    if (body?.confirm !== true) return json(400, { error: "confirmation required" });
    const user = await admin.getUser(token);
    if (!user) return json(401, { error: "invalid token" });
    if (!signedInRecently(user.last_sign_in_at, now())) return json(403, { error: "reauth_required" });
    if (!sameEmail(body?.email, user.email)) return json(400, { error: "email_mismatch" });
    const err = await admin.deleteUser(user.id);
    if (err) return json(500, { error: "could not delete the account" });
    return json(200, { deleted: true });
  };
}
