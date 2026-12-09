import { makeHandler, RECENT_SIGN_IN_MS, type AdminUser } from "./handler.ts";

const NOW = Date.parse("2026-06-01T12:00:00Z");
const ago = (ms: number) => new Date(NOW - ms).toISOString();

const call = (h: (r: Request) => Promise<Response>, init: RequestInit & { headers?: Record<string, string> }) =>
  h(new Request("http://localhost/delete-account", init));

const post = (token: string, body: unknown) => ({ method: "POST", headers: { authorization: `Bearer ${token}` }, body: JSON.stringify(body) });

function fake(users: Record<string, AdminUser>) {
  const deleted: string[] = [];
  return {
    deleted,
    admin: {
      getUser: (t: string) => Promise.resolve(users[t] ?? null),
      deleteUser: (id: string) => { deleted.push(id); return Promise.resolve(null); },
    },
    handler() { return makeHandler(this.admin, () => NOW); },
  };
}

const fresh = (id: string, email: string): AdminUser => ({ id, email, last_sign_in_at: ago(60_000) });

Deno.test("deletes only the user the token belongs to", async () => {
  const f = fake({ "tok-a": fresh("user-a", "a@example.com"), "tok-b": fresh("user-b", "b@example.com") });
  const res = await call(f.handler(), post("tok-a", { confirm: true, email: "a@example.com" }));
  if (res.status !== 200) throw new Error(`status ${res.status}`);
  if (JSON.stringify(f.deleted) !== JSON.stringify(["user-a"])) throw new Error(`deleted ${f.deleted}`);
});

Deno.test("refuses without a token, with a bad token, without confirmation, or with the wrong method", async () => {
  const f = fake({ "tok-a": fresh("user-a", "a@example.com") });
  const h = f.handler();
  const cases: [RequestInit, number][] = [
    [{ method: "POST", body: JSON.stringify({ confirm: true, email: "a@example.com" }) }, 401],
    [post("nope", { confirm: true, email: "a@example.com" }), 401],
    [post("tok-a", { email: "a@example.com" }), 400],
    [{ method: "POST", headers: { authorization: "Bearer tok-a" } }, 400],
    [{ method: "GET", headers: { authorization: "Bearer tok-a" } }, 405],
  ];
  for (const [init, want] of cases) {
    const res = await call(h, init as never);
    if (res.status !== want) throw new Error(`${JSON.stringify(init)} -> ${res.status}, wanted ${want}`);
  }
  if (f.deleted.length) throw new Error("nothing may be deleted in any refused case");
});

Deno.test("a sign-in that is not recent is refused with reauth_required, whatever else is right", async () => {
  const old = (ms: number | null): AdminUser => ({ id: "user-a", email: "a@example.com", last_sign_in_at: ms === null ? null : ago(ms) });
  const stale: [string, AdminUser][] = [
    ["just past the window", old(RECENT_SIGN_IN_MS + 1_000)],
    ["a day old (a refreshed, possibly stolen, token)", old(24 * 3600 * 1000)],
    ["never recorded", old(null)],
    ["not a date", { id: "user-a", email: "a@example.com", last_sign_in_at: "yesterday" }],
    ["far in the future", old(-3600 * 1000)],
    ["absent", { id: "user-a", email: "a@example.com" }],
  ];
  for (const [what, user] of stale) {
    const f = fake({ "tok-a": user });
    const res = await call(f.handler(), post("tok-a", { confirm: true, email: "a@example.com" }));
    const body = await res.json();
    if (res.status !== 403 || body.error !== "reauth_required") throw new Error(`${what}: ${res.status} ${JSON.stringify(body)}`);
    if (f.deleted.length) throw new Error(`${what}: deleted`);
  }
});

Deno.test("a sign-in just inside the window, or a little ahead of this clock, is accepted", async () => {
  for (const at of [RECENT_SIGN_IN_MS - 1_000, 0, -30_000]) {
    const f = fake({ "tok-a": { id: "user-a", email: "a@example.com", last_sign_in_at: ago(at) } });
    const res = await call(f.handler(), post("tok-a", { confirm: true, email: "a@example.com" }));
    if (res.status !== 200 || f.deleted.length !== 1) throw new Error(`${at}: ${res.status}`);
  }
});

Deno.test("the request must repeat the account's email (any letter case), else nothing is deleted", async () => {
  const f = fake({ "tok-a": fresh("user-a", "Ada@Example.com") });
  const h = f.handler();
  for (const email of [undefined, "", "b@example.com", 42, null, ["ada@example.com"]]) {
    const res = await call(h, post("tok-a", { confirm: true, email }));
    const body = await res.json();
    if (res.status !== 400 || body.error !== "email_mismatch") throw new Error(`${JSON.stringify(email)}: ${res.status} ${JSON.stringify(body)}`);
  }
  if (f.deleted.length) throw new Error("a wrong email must delete nothing");
  const ok = await call(h, post("tok-a", { confirm: true, email: "  ada@example.COM " }));
  if (ok.status !== 200 || JSON.stringify(f.deleted) !== JSON.stringify(["user-a"])) throw new Error(`case-insensitive match failed: ${ok.status}`);
});

Deno.test("an account without an email cannot be deleted by a blank email", async () => {
  const f = fake({ "tok-a": { id: "user-a", email: null, last_sign_in_at: ago(1_000) } });
  const res = await call(f.handler(), post("tok-a", { confirm: true, email: "" }));
  if (res.status !== 400 || f.deleted.length) throw new Error(`status ${res.status}`);
});

Deno.test("a failing deletion answers 500 and never claims success", async () => {
  const admin = {
    getUser: () => Promise.resolve(fresh("user-a", "a@example.com")),
    deleteUser: () => Promise.resolve("boom"),
  };
  const res = await call(makeHandler(admin, () => NOW), post("tok-a", { confirm: true, email: "a@example.com" }));
  if (res.status !== 500) throw new Error(`status ${res.status}`);
});
