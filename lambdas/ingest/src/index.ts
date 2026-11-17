import { SQSClient, SendMessageCommand } from '@aws-sdk/client-sqs';
import { useASMWithCache } from '@rfsmart/asm-client';
import { createOboTokenProvider, type TokenProvider } from '@rfsmart/oauth-consumer';
import type { Context, SQSEvent } from 'aws-lambda';
import { asUser, drive, parseMessage, type Deps, type Identity, type IngestMessage } from './drive';

const required = (name: string): string => {
	const v = process.env[name];
	if (!v) {
		throw new Error(`${name} is not set`);
	}
	return v;
};

const hubUrl = required('TAGGART_HUB_URL').replace(/\/+$/, '');
const queueUrl = required('TAGGART_HUB_INGEST_QUEUE_URL');
const asmPath = required('ASM_PATH');
const service = process.env.TAGGART_INGEST_SERVICE ?? '_svc:taggart-ingest';
const hub = process.env.TAGGART_HUB_SERVICE_IDENTITY ?? '_svc:taggart-hub';

const sqs = new SQSClient({});
const providers = new Map<string, TokenProvider>();

// asm-client reads with the `default` profile unless given another, and a
// named profile hides a Lambda's credentials, which only its environment
// holds. Reading once with an empty profile fills the cache mintOnBehalfOf
// reads from.
let secret: Promise<string> | undefined;

const token = async (identity: Identity): Promise<string> => {
	secret ??= useASMWithCache(asmPath, true, '').catch((e: unknown) => {
		secret = undefined;
		throw e;
	});
	await secret;
	const key = `${identity.oid}\n${identity.apiKey ?? ''}`;
	let provider = providers.get(key);
	if (!provider) {
		provider = createOboTokenProvider(asUser(identity), service, hub, asmPath);
		providers.set(key, provider);
	}
	return provider();
};

const requeue = async (message: IngestMessage, group: string, dedup: string): Promise<void> => {
	await sqs.send(new SendMessageCommand({ QueueUrl: queueUrl, MessageBody: JSON.stringify(message), MessageGroupId: group, MessageDeduplicationId: dedup }));
};

const log = (line: string, fields: Record<string, unknown>): void => {
	console.log(JSON.stringify({ msg: line, ...fields }));
};

/**
 * The SQS FIFO trigger, with a batch of one: each message is driven to its
 * end or continued. A failure throws, so the message is received again and,
 * after the queue's last receive, kept in its DLQ.
 */
export const handler = async (event: SQSEvent, context: Context): Promise<void> => {
	const deps: Deps = {
		hubUrl,
		token,
		fetch,
		sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
		remainingMs: () => context.getRemainingTimeInMillis(),
		requeue,
		log,
	};
	for (const record of event.Records) {
		const message = parseMessage(record.body);
		const group = record.attributes.MessageGroupId;
		if (!group) {
			throw new Error(`message ${record.messageId} has no group: the ingest queue is FIFO`);
		}
		try {
			await drive(message, group, deps);
		} catch (e) {
			log('failed', { store: message.store, job: message.job, task: message.task, receives: record.attributes.ApproximateReceiveCount, error: e instanceof Error ? e.message : String(e) });
			throw e;
		}
	}
};
