import pino from "pino";
import { Level } from "./levels";

export interface Logger {
  log(level: Level, message: string): void;
}

export function createLogger(name: string): Logger {
  const base = pino({ name });
  return { log: (level, message) => base[level](message) };
}
