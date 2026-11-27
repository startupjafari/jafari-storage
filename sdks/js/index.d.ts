export interface ChunkProfile { min: number; avg: number; max: number }
export const DEFAULT_PROFILE: Readonly<ChunkProfile>;
export function chunks(data: Uint8Array, profile?: ChunkProfile): Array<[offset: number, length: number]>;
export function cut(data: Uint8Array, start: number, end: number, profile?: ChunkProfile): number;
export function testData(seed: number | bigint, length: number): Uint8Array;

export interface ClientOptions {
  endpoint: string;
  accessKey: string;
  secretKey: string;
  region?: string;
  profile?: ChunkProfile;
  concurrency?: number;
  fetch?: typeof fetch;
}

export interface WriteOptions {
  contentType?: string;
  intent?: string;
  cacheControl?: string;
  metadata?: Record<string, string>;
  tags?: Record<string, string>;
}

export interface DeliveryOptions {
  width?: number;
  dpr?: number;
  formats?: string[];
  variant?: string;
  versionId?: string;
  maxBytes?: number;
  /** Seconds the presigned URL stays valid (default 3600). */
  expires?: number;
}

export interface PrefetchBudget { mode: string; bytesPerMinute: number; concurrency: number; ttlSeconds: number }

export class JafariError extends Error {
  status: number;
  code: string;
  requestId?: string;
  retryable: boolean;
}

export class JafariClient {
  constructor(options: ClientOptions);
  readonly endpoint: string;
  createBucket(bucket: string): Promise<Response>;
  putObject(bucket: string, key: string, bytes: Uint8Array, contentType?: string): Promise<string | null>;
  getObject(bucket: string, key: string): Promise<Uint8Array>;
  capabilities(): Promise<any>;
  intents(): Promise<any>;
  manifest(bucket: string, key: string, versionId?: string): Promise<any>;
  deliveryUrl(bucket: string, key: string, options?: DeliveryOptions): string;
  prefetchBudget(): Promise<PrefetchBudget>;
  search(q: string, options?: SearchOptions): Promise<SearchResult[]>;
  uploadDelta(bucket: string, key: string, data: Uint8Array, options?: WriteOptions): Promise<{
    etag: string; versionId?: string; size: number; chunks: number; uploadedChunks: number; uploadedBytes: number;
  }>;
  downloadDelta(bucket: string, key: string, local?: Uint8Array): Promise<{
    data: Uint8Array; versionId: string; fetchedBytes: number; reusedBytes: number;
  }>;
  resumable(bucket: string, key: string, options?: WriteOptions): Promise<ResumableUpload>;
  resume(uploadId: string, partSize?: number): ResumableUpload;
  addRelation(bucket: string, key: string, relation: string, target: { bucket: string; key: string }): Promise<any>;
  deletePlan(bucket: string, key: string): Promise<any>;
}

export class ResumableUpload {
  readonly id: string;
  readonly partSize: number;
  received(): Promise<number[]>;
  part(number: number, bytes: Uint8Array): Promise<Response>;
  upload(data: Uint8Array): Promise<{ key: string; etag: string; size: number; versionId?: string }>;
  complete(): Promise<{ key: string; etag: string; size: number; versionId?: string }>;
  abort(): Promise<Response>;
}

export class PrefetchScheduler {
  constructor(client: JafariClient, options?: { load?: (url: string, item: object) => Promise<number>; now?: () => number });
  enqueue(bucket: string, key: string, options?: { priority?: number; width?: number; dpr?: number; formats?: string[]; estimatedBytes?: number }): Promise<void>;
  cancel(bucket: string, key: string): void;
  /** Resolves once nothing is loading. */
  drain(): Promise<void>;
  stop(): void;
}

export interface SearchOptions {
  bucket?: string;
  prefix?: string;
  mode?: 'text' | 'semantic' | 'hybrid';
  type?: string;
  limit?: number;
}

export interface SearchResult {
  bucket: string;
  key: string;
  versionId: string;
  contentType?: string;
  intent?: string;
  size: number;
  lastModified: string;
  score: number;
  /** Matched terms are wrapped in `[` `]`. */
  snippet?: string;
}
