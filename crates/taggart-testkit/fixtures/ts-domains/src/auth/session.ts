import { PasswordHash, verifyPassword } from "./password";

export interface User {
  username: string;
  password: PasswordHash;
}

export class Session {
  constructor(public user: User, public expiresAt: Date) {}

  expired(now: Date): boolean {
    return now >= this.expiresAt;
  }
}

export function login(user: User, password: string, ttlMinutes: number): Session | undefined {
  if (!verifyPassword(password, user.password)) {
    return undefined;
  }
  return new Session(user, new Date(Date.now() + ttlMinutes * 60_000));
}
