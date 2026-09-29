import { createHash, randomBytes } from "node:crypto";

export interface PasswordHash {
  salt: string;
  digest: string;
}

export function hashPassword(password: string): PasswordHash {
  const salt = randomBytes(16).toString("hex");
  const digest = createHash("sha256").update(salt + password).digest("hex");
  return { salt, digest };
}

export function verifyPassword(password: string, stored: PasswordHash): boolean {
  const digest = createHash("sha256").update(stored.salt + password).digest("hex");
  return digest === stored.digest;
}
