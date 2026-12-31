import type { JavaVersion } from './protocol';
import type { FramePatch, WindowMeta } from './canvas-host';

export type StagedFile = {
  path: string;
  bytes: Uint8Array;
};

export type GuiRuntimeApp = {
  id: string;
  filename: string;
  label: string;
};

export type GuiAppKind = 'swing' | 'awt' | 'applet' | 'jnlp' | 'jar';

export type GuiLaunchCommand = {
  type: 'launch';
  launchId: number;
  javaVersion: JavaVersion;
  kind: GuiAppKind;
  mainClass: string;
  args?: string[];
  entryFile?: string;
  runtimeApp?: GuiRuntimeApp;
  viewportWidth: number;
  viewportHeight: number;
  allowRemoteFetch: boolean;
  trustAll: boolean;
  files: StagedFile[];
  remoteUrl?: string;
};

export type GuiWorkerCommand =
  GuiLaunchCommand | { type: 'event'; eventJson: string } | { type: 'stop'; launchId?: number };

export type GuiHostRequest =
  | { type: 'OpenUrl'; url: string }
  | { type: 'DownloadFile'; filename: string; bytes: number[] }
  | { type: 'SetClipboardText'; text: string }
  | { type: 'Beep' }
  | { type: 'Notify'; caption: string; text: string }
  | { type: 'JsEval'; requestId: number; script: string };

export type GuiAudioChunk =
  | { kind: 'pcm'; sampleRate: number; channels: number; pcm: Float32Array }
  | { kind: 'midi'; midi: Uint8Array };

export type GuiWorkerMessage = {
  type: string;
  launchId?: number;
  text?: string;
  progress?: number;
  stream?: string;
  message?: string;
  error?: string | null;
  running?: boolean;
  windows?: WindowMeta[];
  frames?: FramePatch[];
  console?: { stream: string; text: string }[];
  hostRequests?: GuiHostRequest[];
  audio?: GuiAudioChunk[];
  jitStats?: { compiled: number; released: number; tableLength: number };
};
