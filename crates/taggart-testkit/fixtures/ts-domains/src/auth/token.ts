import { createHmac } from "node:crypto";
import { Session } from "./session";

export function issueToken(session: Session, secret: string): string {
  const payload = `${session.user.username}.${session.expiresAt.getTime()}`;
  const signature = createHmac("sha256", secret).update(payload).digest("hex");
  return `${payload}.${signature}`;
}

export function verifyToken(token: string, secret: string): string | undefined {
  const [username, expires, signature] = token.split(".");
  const expected = createHmac("sha256", secret).update(`${username}.${expires}`).digest("hex");
  if (signature !== expected || Number(expires) < Date.now()) {
    return undefined;
  }
  return username;
}
