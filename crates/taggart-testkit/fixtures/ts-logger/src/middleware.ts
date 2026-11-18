import { createLogger } from "./logger";
import { Level } from "./levels";

export interface MiddlewareOptions {
  name: string;
}

export function requestLogger(options: MiddlewareOptions) {
  const logger = createLogger(options.name);
  return (path: string) => logger.log(Level.Info, path);
}
