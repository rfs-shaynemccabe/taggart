import { createHash } from 'crypto';
import type { JWTUserPayload } from '@rfsmart/oauth-consumer';

/** Whom the hub's on-behalf tokens name: the person whose API key sent the job. */
export type Identity = {
	oid: string;
	userPrincipal?: string | null;
	apiKey?: string | null;
};

/**
 * A message from the ingest queue. The hub sends `commit` when a job is
 * submitted and one `task` per extraction; this Lambda sends a message's
 * continuation, with `attempt` counted up, when it runs short of time.
 */
export type IngestMessage = {
	kind: 'commit' | 'task';
	store: string;
	job: string;
	task?: string;
	identity: Identity;
	attempt?: number;
};

/** The hub's answer to `advance` and `start`: call again after `wait` seconds, if it is set. */
export type IngestStep = {
	job: { id: string; status: string; phase: string; error?: string | null };
	task?: { id: string; status: string; error?: string | null } | null;
	wait?: number | null;
};

export type Deps = {
	hubUrl: string;
	/** A bearer token from the ingest service for `identity`, addressed to the hub. */
	token: (identity: Identity) => Promise<string>;
	fetch: typeof fetch;
	sleep: (ms: number) => Promise<void>;
	/** Milliseconds before the Lambda is stopped. */
	remainingMs: () => number;
	/** Sends `message` to the queue again, in `group`. */
	requeue: (message: IngestMessage, group: string, dedup: string) => Promise<void>;
	log: (line: string, fields: Record<string, unknown>) => void;
};

/** Time kept back for sending the continuation before the Lambda is stopped. */
export const MARGIN_MS = 60_000;

const nonEmpty = (v: unknown): v is string => typeof v === 'string' && v.length > 0;

/** The message in `body`, or an error saying what is wrong with it. */
export const parseMessage = (body: string): IngestMessage => {
	const m = JSON.parse(body) as Partial<IngestMessage>;
	if (m.kind !== 'commit' && m.kind !== 'task') {
		throw new Error(`an ingest message is a commit or a task, not ${JSON.stringify(m.kind)}`);
	}
	if (!nonEmpty(m.store) || !nonEmpty(m.job) || (m.kind === 'task' && !nonEmpty(m.task))) {
		throw new Error('an ingest message names its store, job and, for a task, the task');
	}
	if (!m.identity || !nonEmpty(m.identity.oid) || !nonEmpty(m.identity.apiKey)) {
		throw new Error(`job ${m.job}'s message names no oid and API key to act for`);
	}
	return m as IngestMessage;
};

/** `identity` as the user `mintOnBehalfOf` takes. */
export const asUser = (identity: Identity): JWTUserPayload => ({
	userPrincipal: identity.userPrincipal ?? '',
	accountDiscriminator: '',
	platform: 'internal',
	oid: identity.oid,
	...(identity.apiKey ? { apiKey: identity.apiKey } : {}),
});

/** A message group or deduplication id: itself while SQS takes it, else its SHA-256, as the hub makes them. */
export const sqsId = (s: string): string =>
	s.length <= 128 && /^[\x21-\x7e]+$/.test(s) ? s : createHash('sha256').update(s).digest('hex');

/** The deduplication id of `message`'s continuation. */
export const continuationId = (m: IngestMessage): string =>
	sqsId(`${m.store}/${m.job}/${m.task ?? 'commit'}/${m.attempt ?? 0}`);

const post = async (deps: Deps, m: IngestMessage, path: string): Promise<IngestStep> => {
	const response = await deps.fetch(`${deps.hubUrl}${path}`, {
		method: 'POST',
		headers: { authorization: `Bearer ${await deps.token(m.identity)}` },
	});
	const text = await response.text();
	if (!response.ok) {
		throw new Error(`POST ${path}: ${response.status} ${text.slice(0, 500)}`);
	}
	return JSON.parse(text) as IngestStep;
};

/**
 * Takes `message` as far as the hub lets it: a commit is advanced until the
 * hub has no more to do for it, a task started and polled until it ends,
 * then reported done. When the next wait would leave less than
 * [`MARGIN_MS`], the message is sent again to carry on from there.
 * Answers whether it finished or was continued; throws when the hub fails,
 * so SQS retries the message and, after its last receive, keeps it in the DLQ.
 */
export const drive = async (m: IngestMessage, group: string, deps: Deps): Promise<'finished' | 'continued'> => {
	const enc = encodeURIComponent;
	const base = `/v1/stores/${enc(m.store)}/ingest/${enc(m.job)}`;
	const step = m.kind === 'commit' ? `${base}/advance` : `${base}/tasks/${enc(m.task!)}/start`;
	for (;;) {
		const s = await post(deps, m, step);
		deps.log('step', { store: m.store, job: m.job, task: m.task, status: s.job.status, phase: s.job.phase, taskStatus: s.task?.status, wait: s.wait });
		if (s.wait == null) {
			break;
		}
		const wait = s.wait * 1000;
		if (deps.remainingMs() - wait < MARGIN_MS) {
			const next = { ...m, attempt: (m.attempt ?? 0) + 1 };
			await deps.requeue(next, group, continuationId(next));
			deps.log('continued', { store: m.store, job: m.job, task: m.task, attempt: next.attempt });
			return 'continued';
		}
		await deps.sleep(wait);
	}
	if (m.kind === 'task') {
		const s = await post(deps, m, `${base}/tasks/${enc(m.task!)}/done`);
		deps.log('done', { store: m.store, job: m.job, task: m.task, status: s.job.status, phase: s.job.phase, taskStatus: s.task?.status });
	}
	return 'finished';
};
