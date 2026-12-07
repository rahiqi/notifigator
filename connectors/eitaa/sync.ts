import { createHash } from "node:crypto";

function peerKey(peer) {
  for (const kind of ["channel", "chat", "user"]) {
    const id = peer?.[kind + "_id"];
    if (id != null) return kind + ":" + id;
  }
}

function events(response, account, node) {
  const messages = [...(response.new_messages || [])];
  for (const update of response.other_updates || []) {
    if (["updateNewMessage", "updateNewChannelMessage"].includes(update._)) messages.push(update.message);
  }
  const rows = [];
  for (const m of messages) {
    if (m?._ !== "message" || m.pFlags?.out || m.out === true) continue;
    const dialog = peerKey(m.peer_id);
    if (!dialog || m.id == null) throw new Error("Missing message identity");
    const native = dialog + ":" + m.id;
    const hash = createHash("sha256").update(JSON.stringify(["eitaa", account, native])).digest("hex").slice(0, 32);
    const uid = m.from_id?.user_id ?? m.peer_id?.user_id;
    const user = (response.users || []).find(u => uid != null && String(u.id) === String(uid));
    const chat = (response.chats || []).find(c => dialog === "channel:" + c.id || dialog === "chat:" + c.id);
    const title = chat?.title || null;
    rows.push({
      id: [hash.slice(0,8),hash.slice(8,12),hash.slice(12,16),hash.slice(16,20),hash.slice(20)].join("-"),
      dedup_key: hash, platform: {kind: "eitaa"}, origin_node_id: node, native_ref: native,
      sender_name: [user?.first_name, user?.last_name].filter(Boolean).join(" ") || title || dialog,
      thread_title: title, preview_lines: [m.message || "[Media]"], priority: "normal",
      can_quick_reply: false, can_deep_link: false, unread: true, archived: false,
      created_at_ms: Number(m.date) * 1000,
    });
  }
  return rows;
}

export function validate(response, types) {
  if (types.includes(response?._)) return response;
  // Only propagate protocol error identifiers, never a raw response.
  const label = response?._ === "error" ? response.text : response?._;
  throw new Error(/^[A-Z_0-9.]{1,80}$/i.test(label || "") ? label : "Unexpected Eitaa response");
}

export class UpdateFeed {
  constructor(client, account, node, cursor, commit) {
    Object.assign(this, {client, account, node, cursor, commit});
    this.hashes = new Map();
    this.refreshed = 0;
    this.turn = 0;
  }

  persist(cursor, response = {}) {
    this.commit(cursor, events(response, this.account, this.node));
    this.cursor = cursor;
  }

  async refreshDialogs() {
    const state = this.cursor || validate(await this.client.getState(), ["updates.state"]);
    const ds = validate(await this.client.getDialogs(), ["messages.dialogs", "messages.dialogsSlice"]);
    this.hashes = new Map((ds.chats || []).map(c => [String(c.id), c.access_hash]));
    const channels = {...this.cursor?.channels};
    for (const d of ds.dialogs) {
      const id = d.peer?.channel_id;
      if (id != null && d.pts != null && channels[id] == null) channels[id] = d.pts;
    }
    this.persist({pts: state.pts, date: state.date, channels});
    this.refreshed = Date.now();
  }

  async poll() {
    if (!this.cursor || Date.now() - this.refreshed > 60000) await this.refreshDialogs();
    const old = this.cursor;
    const r = validate(await this.client.getDifference(old.pts, old.date),
      ["updates.difference", "updates.differenceSlice", "updates.differenceEmpty"]);
    const next = r.state || r.intermediate_state || (r._ === "updates.differenceEmpty" && old);
    if (next?.pts == null || next.date == null) throw new Error("Missing account cursor");
    this.persist({...old, pts: next.pts, date: r.date ?? next.date}, r);

    // Eitaa can advance a channel without any hint in the account feed.
    // Service one saved channel per cycle even if the account feed is empty.
    const ids = Object.keys(this.cursor.channels);
    if (!ids.length) return;
    const id = ids[this.turn++ % ids.length];
    const pts = this.cursor.channels[id];
    const d = validate(await this.client.getChannelUpdates(id, pts, this.hashes.get(id) ?? 0),
      ["updates.channelDifference", "updates.channelDifferenceEmpty"]);
    if (d.pts == null || d.pts < pts) throw new Error("Invalid channel cursor");
    this.persist({...this.cursor, channels: {...this.cursor.channels, [id]: d.pts}}, d);
  }
}
