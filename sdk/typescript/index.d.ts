export type TaskStatus = "queued" | "active" | "paused" | "completed" | "failed" | "canceled";
export type Priority = "low" | "normal" | "high";

export interface DownloadRequest {
  url: string;
  filename?: string;
  directory?: string;
  connections?: number;
  priority?: Priority;
  checksum?: string;
}

export interface TaskSnapshot {
  id: string;
  url: string;
  filename: string;
  directory: string;
  status: TaskStatus;
  priority: Priority;
  downloaded: number;
  total_size: number | null;
  speed_bps: number;
  eta_secs: number | null;
  connections: number;
  checksum: string | null;
  error: string | null;
  path: string | null;
  created_at: number;
  updated_at: number;
  completed_at: number | null;
}

export interface Progress {
  downloaded: number;
  total: number | null;
  percentage: number;
  speedBps: number;
  etaSeconds: number | null;
  connections: number;
}

export interface VerifyReport {
  algorithm: "sha256" | "sha512" | "blake3";
  expected: string;
  actual: string;
  matches: boolean;
  bytes_hashed: number;
}

export interface EngineEvent {
  type: "added" | "updated" | "progress" | "removed";
  task?: TaskSnapshot;
  id?: string;
  progress?: Progress;
}

export interface EventSubscription {
  addListener(listener: (event: EngineEvent) => void): () => void;
  close(): void;
}

export interface EngineOptions {
  baseUrl?: string;
  token?: string;
  fetchImpl?: typeof fetch;
  WebSocketImpl?: typeof WebSocket;
}

export class DownloadEngine {
  static create(options?: EngineOptions): Promise<DownloadEngine>;
  download(request: DownloadRequest): Promise<DownloadTask>;
  getTask(id: string): Promise<TaskSnapshot | null>;
  listTasks(): Promise<TaskSnapshot[]>;
  getProgress(id: string): Promise<Progress | null>;
  pause(id: string): Promise<void>;
  resume(id: string): Promise<void>;
  cancel(id: string): Promise<void>;
  retry(id: string): Promise<void>;
  delete(id: string, deleteFile?: boolean): Promise<void>;
  setPriority(id: string, priority: Priority): Promise<void>;
  verifyIntegrity(id: string): Promise<VerifyReport>;
  subscribe(onEvent: (event: EngineEvent) => void): EventSubscription;
}

export class DownloadTask {
  readonly id: string;
  snapshot(): Promise<TaskSnapshot | null>;
  progress(): Promise<Progress | null>;
  pause(): Promise<void>;
  resume(): Promise<void>;
  cancel(): Promise<void>;
  retry(): Promise<void>;
  verify(): Promise<VerifyReport>;
  setPriority(priority: Priority): Promise<void>;
  delete(deleteFile?: boolean): Promise<void>;
  wait(options?: { timeoutMs?: number; pollMs?: number }): Promise<TaskSnapshot | null>;
}

export function progressOf(task: TaskSnapshot): Progress;
export function normalizeBase(baseUrl?: string): string;
