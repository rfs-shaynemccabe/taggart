import { createLogger, middleware, type Logger } from "@acme/logger";
import * as fs from "node:fs";
import { z } from "zod";
import { handle } from "./routes";

const Config = z.object({ name: z.string() });

export function start(path: string): Logger {
  const config = Config.parse(JSON.parse(fs.readFileSync(path, "utf8")));
  const logger = createLogger(config.name);
  handle(middleware({ name: config.name }));
  return logger;
}
