import Caller from "eitaabun/MTCaller.ts";
import { request, templateBody } from "eitaabun/mtproto/connection.js";
export { genPassword } from "eitaabun/utils.ts";

export class EitaaClient extends Caller {
  // Upstream always sends zero here. Private channels need the access hash
  // returned with their entry in the authenticated account's dialog list.
  getChannelUpdates(channel_id, pts, access_hash) {
    const body = templateBody("updates.getChannelDifference", {
      channel: {_: "inputChannel", channel_id, access_hash},
      filter: {_: "channelMessagesFilterEmpty"}, pts, limit: 30, flags: 0,
    });
    return request(templateBody("eitaaObject", {
      token: this.getToken(), imei: this.getImei(), packed_data: body.getBytes(true),
      layer: 133, flags: 32,
    }));
  }
}
