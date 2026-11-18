export * from "./logger";
export { requestLogger as middleware, type MiddlewareOptions } from "./middleware";
export * as sinks from "./sinks/console";
import { Level } from "./levels";
export { Level };
export default "acme-logger";
