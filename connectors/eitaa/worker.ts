import { Database } from "bun:sqlite";
import { createInterface } from "node:readline";
import { EitaaClient, genPassword } from "./client";
import { UpdateFeed, validate } from "./sync";

// Standard output is a private request/reply pipe. Do not log protocol
// responses: they can contain login tokens, phone numbers and private text.
console.log = console.debug = console.warn = console.error = () => {};
const [outboxPath, node] = process.argv.slice(2);
const db = new Database(outboxPath, {create: false});
db.exec("PRAGMA busy_timeout=5000");
const load = db.query("SELECT secret_value FROM connector_secrets WHERE connector_id=?");
const put = db.query("INSERT INTO connector_secrets VALUES (?,?) ON CONFLICT(connector_id) DO UPDATE SET secret_value=excluded.secret_value");
const enqueue = db.query("INSERT OR IGNORE INTO outbox (id,payload_json,created_at_ms) VALUES (?,?,?)");
const client = new EitaaClient();
const sessionKey = "eitaa:session";
let session = JSON.parse(load.get(sessionKey)?.secret_value ?? "null");
let feed, phone, otp, inserted;
let stage = "phone_number";
let loginNotice = "";
const prompts = {
  phone_number: "Enter the Eitaa account phone number, including +98.",
  otp_code: "Enter the login code Eitaa sent you.",
  two_factor_password: "Enter your Eitaa two-step password.",
};
function prompt(message = "") {
  return {state: "awaiting_input", prompt_kind: stage,
    instructions: [message, prompts[stage]].filter(Boolean).join(" "), qr_data_url: null};
}

function openFeed() {
  client.setToken(session.token);
  client.setImei(session.imei);
  const key = "eitaa:cursor:" + session.account;
  const cursor = JSON.parse(load.get(key)?.secret_value ?? "null");
  feed = new UpdateFeed(client, session.account, node, cursor, db.transaction((next, events) => {
    for (const e of events) enqueue.run(e.id, JSON.stringify(e), e.created_at_ms);
    put.run(key, JSON.stringify(next));
    inserted ||= events.length > 0;
  }));
}

async function submit(value) {
  if (stage === "phone_number") {
    phone = value.replace(/[\s-]/g, "");
    if (!/^\+98\d{10}$/.test(phone)) return prompt("Use the format +989123456789.");
    client.setImei(client.generateWebImei());
    validate(await client.sendCode(phone), ["auth.sentCode"]);
    stage = "otp_code";
    return prompt();
  }
  let r;
  if (stage === "otp_code") {
    otp = value.trim();
    r = await client.login(phone, otp);
    if (r.text === "SESSION_PASSWORD_NEEDED") {
      stage = "two_factor_password";
      return prompt();
    }
  } else {
    const challenge = await client.getPassword();
    if (!challenge.current_salt) throw new Error("Missing password challenge");
    const formatted = phone.replace(/^(\+98)(\d{3})(\d{3})(\d{4})$/, "$1 $2 $3 $4");
    const hash = await genPassword(value, new Uint8Array(challenge.current_salt), false);
    r = await client.checkPassword2(new Uint8Array(hash), otp, formatted);
  }
  validate(r, ["auth.authorization"]);
  if (!r.token || !r.user?.id) throw new Error("Incomplete login response");
  const next = {token: r.token, imei: client.getImei(), account: String(r.user.id)};
  put.run(sessionKey, JSON.stringify(next));
  session = next;
  phone = otp = undefined;
  openFeed();
}

async function step(value) {
  if (!session) {
    if (!value) return prompt(loginNotice);
    loginNotice = "";
    try {
      const next = await submit(value);
      if (next) return next;
    } catch (e) {
      if (e.message === "PHONE_CODE_EXPIRED") stage = "phone_number";
      loginNotice = "Sign-in failed. Check the value and try again.";
      return prompt(loginNotice);
    }
  }
  if (!feed) openFeed();
  try {
    await feed.poll();
  } catch (e) {
    if (e.message === "eitaaUpdatesExpireToken") {
      const refreshed = validate(await client.refreshToken(), ["eitaa_updates_token"]);
      if (!refreshed.token) throw new Error("Token refresh failed");
      put.run(sessionKey, JSON.stringify({...session, token: refreshed.token}));
      session.token = refreshed.token;
      client.setToken(session.token);
      return {state: "starting"};
    }
    if (e.message !== "INVALID_LOGIN") throw e;
    put.run(sessionKey, "null");
    client.setToken("");
    session = feed = undefined;
    stage = "phone_number";
    return prompt("Eitaa requires a new sign-in.");
  }
  return {state: "authenticated", account_label: "Eitaa"};
}

for await (const line of createInterface({input: process.stdin})) {
  inserted = false;
  let auth;
  try { auth = await step(JSON.parse(line).value); }
  catch { auth = {state: "error", message: "Eitaa sync could not complete. Retrying from the saved position."}; }
  process.stdout.write(JSON.stringify({auth, inserted}) + "\n");
}
