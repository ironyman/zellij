// Push notifications: Firebase Cloud Messaging (HTTP v1, Android and iOS) and Pebble timeline pins.
// Both are optional: FCM needs a service account (`ZRS_FCM_SERVICE_ACCOUNT`), the timeline only the
// user token each Pebble app registers with.

import { readFileSync } from "node:fs";
import { createSign } from "node:crypto";
import type { Device, Notification } from "./store.ts";

export interface PushResult {
  device: string;
  ok: boolean;
  /** The token is no longer valid: forget it. */
  invalidToken?: boolean;
  error?: string;
}

interface ServiceAccount {
  project_id: string;
  client_email: string;
  private_key: string;
  token_uri?: string;
}

const FCM_SCOPE = "https://www.googleapis.com/auth/firebase.messaging";
/** The Android notification channel the app creates (see `notifications.dart`). */
const ANDROID_CHANNEL = "ai_tasks";

export class Pusher {
  private account: ServiceAccount | null;
  private accessToken: { token: string; expires: number } | null = null;
  private timelineUrl: string;
  private fetch: typeof fetch;

  constructor(options: { serviceAccountPath?: string; timelineUrl?: string; fetch?: typeof fetch }) {
    this.account = options.serviceAccountPath
      ? (JSON.parse(readFileSync(options.serviceAccountPath, "utf8")) as ServiceAccount)
      : null;
    this.timelineUrl = (options.timelineUrl ?? "https://timeline-api.rebble.io").replace(/\/$/, "");
    this.fetch = options.fetch ?? fetch;
  }

  get fcmEnabled() {
    return this.account !== null;
  }

  /** Pushes the notification to every device that has a push token. */
  async push(hostId: string, devices: Device[], notification: Notification): Promise<PushResult[]> {
    const jobs = devices
      .filter((device) => device.push)
      .map(async (device): Promise<PushResult> => {
        try {
          if (device.push!.kind === "fcm") {
            return await this.pushFcm(hostId, device, notification);
          }
          return await this.pushTimeline(device, notification);
        } catch (e) {
          return { device: device.id, ok: false, error: String(e) };
        }
      });
    return Promise.all(jobs);
  }

  private async pushFcm(hostId: string, device: Device, n: Notification): Promise<PushResult> {
    if (!this.account) return { device: device.id, ok: false, error: "FCM is not configured" };
    const token = await this.fcmAccessToken();
    // (data values must be strings)
    const data: Record<string, string> = { host_id: hostId, id: n.id, kind: n.kind, title: n.title, body: n.body };
    if (n.task_id) data.task_id = n.task_id;
    if (n.session_id) data.session_id = n.session_id;
    const response = await this.fetch(
      `https://fcm.googleapis.com/v1/projects/${this.account.project_id}/messages:send`,
      {
        method: "POST",
        headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
        body: JSON.stringify({
          message: {
            token: device.push!.token,
            notification: { title: n.title, body: n.body },
            data,
            android: {
              priority: "high",
              notification: { channel_id: ANDROID_CHANNEL, tag: n.task_id ?? n.session_id ?? n.id },
            },
            apns: {
              headers: { "apns-priority": "10" },
              payload: { aps: { sound: "default", "thread-id": n.task_id ?? n.session_id ?? "zellij" } },
            },
          },
        }),
      },
    );
    if (response.ok) return { device: device.id, ok: true };
    const text = await response.text();
    // https://firebase.google.com/docs/reference/fcm/rest/v1/ErrorCode
    const invalidToken = response.status === 404 || /UNREGISTERED|INVALID_ARGUMENT.*token/i.test(text);
    return { device: device.id, ok: false, invalidToken, error: `FCM ${response.status}: ${text.slice(0, 300)}` };
  }

  /** An OAuth access token for FCM, from a JWT signed with the service account's key. */
  private async fcmAccessToken(): Promise<string> {
    const time = Math.floor(Date.now() / 1000);
    if (this.accessToken && this.accessToken.expires > time + 60) return this.accessToken.token;
    const account = this.account!;
    const tokenUri = account.token_uri ?? "https://oauth2.googleapis.com/token";
    const encode = (value: object) => Buffer.from(JSON.stringify(value)).toString("base64url");
    const unsigned = `${encode({ alg: "RS256", typ: "JWT" })}.${encode({
      iss: account.client_email,
      scope: FCM_SCOPE,
      aud: tokenUri,
      iat: time,
      exp: time + 3600,
    })}`;
    const signature = createSign("RSA-SHA256").update(unsigned).sign(account.private_key, "base64url");
    const response = await this.fetch(tokenUri, {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({
        grant_type: "urn:ietf:params:oauth:grant-type:jwt-bearer",
        assertion: `${unsigned}.${signature}`,
      }),
    });
    if (!response.ok) throw new Error(`OAuth ${response.status}: ${(await response.text()).slice(0, 300)}`);
    const body = (await response.json()) as { access_token: string; expires_in: number };
    this.accessToken = { token: body.access_token, expires: time + body.expires_in };
    return body.access_token;
  }

  /** A timeline pin (shown on the watch as a notification too), see the Pebble timeline API. */
  private async pushTimeline(device: Device, n: Notification): Promise<PushResult> {
    const pinId = `zellij-${n.id}`.replace(/[^A-Za-z0-9_-]/g, "-").slice(0, 64);
    const layout = {
      type: "genericPin",
      title: n.title.slice(0, 64),
      body: n.body.slice(0, 512),
      tinyIcon: n.kind === "failed" ? "system://images/RESULT_FAILED" : "system://images/NOTIFICATION_FLAG",
    };
    const response = await this.fetch(`${this.timelineUrl}/v1/user/pins/${pinId}`, {
      method: "PUT",
      headers: { "content-type": "application/json", "x-user-token": device.push!.token },
      body: JSON.stringify({
        id: pinId,
        time: new Date(n.time * 1000).toISOString(),
        layout,
        createNotification: { layout: { ...layout, type: "genericNotification" } },
      }),
    });
    if (response.ok) return { device: device.id, ok: true };
    const text = await response.text();
    return {
      device: device.id,
      ok: false,
      invalidToken: response.status === 410,
      error: `timeline ${response.status}: ${text.slice(0, 300)}`,
    };
  }
}
