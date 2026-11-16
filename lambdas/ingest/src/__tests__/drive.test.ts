import { asUser, continuationId, drive, MARGIN_MS, parseMessage, sqsId, type Deps, type IngestMessage, type IngestStep } from '../drive';

const identity = { oid: 'sam', userPrincipal: 'sam@example.com', apiKey: 'k-ingest' };
const commit: IngestMessage = { kind: 'commit', store: 'st', job: 'j1', identity };
const task: IngestMessage = { kind: 'task', store: 'st', job: 'j1', task: 'd0', identity };

const step = (status: string, wait?: number, taskStatus?: string): IngestStep => ({
	job: { id: 'j1', status, phase: 'declare' },
	...(taskStatus ? { task: { id: 'd0', status: taskStatus } } : {}),
	...(wait === undefined ? {} : { wait }),
});

type Call = { url: string; auth: string | undefined };

/** A hub that answers each POST with the next of `answers`, and the deps that reach it. */
const hub = (answers: Array<IngestStep | { status: number; text: string }>, remaining = 15 * 60_000) => {
	const calls: Call[] = [];
	const slept: number[] = [];
	const requeued: Array<{ message: IngestMessage; group: string; dedup: string }> = [];
	let clock = remaining;
	const fetch = (async (url: string, init?: RequestInit) => {
		calls.push({ url, auth: (init?.headers as Record<string, string>)?.authorization });
		const a = answers.shift();
		if (!a) {
			throw new Error(`no answer for ${url}`);
		}
		if ('status' in a && typeof a.status === 'number') {
			return new Response(a.text, { status: a.status });
		}
		return new Response(JSON.stringify(a), { status: 200 });
	}) as typeof globalThis.fetch;
	const deps: Deps = {
		hubUrl: 'https://hub.example',
		token: async (i) => `token-for-${i.oid}`,
		fetch,
		sleep: async (ms) => {
			slept.push(ms);
			clock -= ms;
		},
		remainingMs: () => clock,
		requeue: async (message, group, dedup) => {
			requeued.push({ message, group, dedup });
		},
		log: () => {},
	};
	return { deps, calls, slept, requeued };
};

describe('drive', () => {
	it('advances a commit until the hub has nothing to wait for', async () => {
		const h = hub([step('running', 5), step('running', 5), step('running')]);
		expect(await drive(commit, 'st/repo:shop', h.deps)).toBe('finished');
		expect(h.calls.map((c) => c.url)).toEqual(Array(3).fill('https://hub.example/v1/stores/st/ingest/j1/advance'));
		expect(h.calls.every((c) => c.auth === 'Bearer token-for-sam')).toBe(true);
		expect(h.slept).toEqual([5000, 5000]);
		expect(h.requeued).toEqual([]);
	});

	it('starts a task, polls it to its end, then reports it done', async () => {
		const h = hub([step('running', 15, 'pending'), step('running', 10, 'running'), step('running', undefined, 'done'), step('running', undefined, 'done')]);
		expect(await drive(task, 'st/seg:repo:shop/shop', h.deps)).toBe('finished');
		const base = 'https://hub.example/v1/stores/st/ingest/j1/tasks/d0';
		expect(h.calls.map((c) => c.url)).toEqual([`${base}/start`, `${base}/start`, `${base}/start`, `${base}/done`]);
		expect(h.slept).toEqual([15_000, 10_000]);
	});

	it('reports a task the hub skipped as done', async () => {
		const h = hub([step('failed', undefined, 'skipped'), step('failed', undefined, 'skipped')]);
		expect(await drive(task, 'g', h.deps)).toBe('finished');
		expect(h.calls.map((c) => c.url.split('/').pop())).toEqual(['start', 'done']);
	});

	it('sends the message again, counted up, rather than run out of time', async () => {
		const h = hub([step('running', 10, 'running'), step('running', 10, 'running')], MARGIN_MS + 15_000);
		expect(await drive(task, 'st/seg:x', h.deps)).toBe('continued');
		expect(h.slept).toEqual([10_000]);
		expect(h.requeued).toEqual([{ message: { ...task, attempt: 1 }, group: 'st/seg:x', dedup: 'st/j1/d0/1' }]);
		expect(h.calls.map((c) => c.url.split('/').pop())).toEqual(['start', 'start']);

		const again = hub([step('running', 10, 'running')], MARGIN_MS);
		await drive({ ...task, attempt: 1 }, 'st/seg:x', again.deps);
		expect(again.requeued[0].dedup).toBe('st/j1/d0/2');
	});

	it('throws when the hub fails, so SQS retries the message', async () => {
		const h = hub([{ status: 409, text: '{"error":"conflict","message":"job j1 is still uploading"}' }]);
		await expect(drive(commit, 'g', h.deps)).rejects.toThrow(/409 .*still uploading/);
		const done = hub([step('running', undefined, 'done'), { status: 502, text: 'bad gateway' }]);
		await expect(drive(task, 'g', done.deps)).rejects.toThrow(/tasks\/d0\/done: 502/);
	});

	it('escapes the path parts', async () => {
		const h = hub([step('done')]);
		await drive({ ...commit, store: 'a b', job: 'j/2' }, 'g', h.deps);
		expect(h.calls[0].url).toBe('https://hub.example/v1/stores/a%20b/ingest/j%2F2/advance');
	});
});

describe('messages', () => {
	it('takes what the hub sends', () => {
		const body = JSON.stringify({ kind: 'task', store: 'st', job: 'j1', task: 'l3', identity: { oid: 'sam', userPrincipal: null, apiKey: 'k' } });
		expect(parseMessage(body)).toEqual({ kind: 'task', store: 'st', job: 'j1', task: 'l3', identity: { oid: 'sam', userPrincipal: null, apiKey: 'k' } });
	});

	it('refuses what it cannot act on', () => {
		expect(() => parseMessage('{"kind":"other","store":"s","job":"j","identity":{"oid":"o","apiKey":"k"}}')).toThrow(/commit or a task/);
		expect(() => parseMessage('{"kind":"task","store":"s","job":"j","identity":{"oid":"o","apiKey":"k"}}')).toThrow(/names its store/);
		expect(() => parseMessage('{"kind":"commit","store":"s","job":"j","identity":{"oid":"o"}}')).toThrow(/API key/);
	});

	it('acts for the key the job was sent with', () => {
		expect(asUser(identity)).toEqual({ userPrincipal: 'sam@example.com', accountDiscriminator: '', platform: 'internal', oid: 'sam', apiKey: 'k-ingest' });
		expect(asUser({ oid: 'sam', userPrincipal: null, apiKey: 'k' }).userPrincipal).toBe('');
	});

	it('makes ids SQS takes, as the hub does', () => {
		expect(sqsId('st/repo:shop')).toBe('st/repo:shop');
		expect(sqsId('x'.repeat(129))).toMatch(/^[0-9a-f]{64}$/);
		expect(sqsId('has space')).toMatch(/^[0-9a-f]{64}$/);
		expect(continuationId(commit)).toBe('st/j1/commit/0');
	});
});
