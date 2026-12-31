import type { GuiRuntimeApp } from '../shared/gui-protocol';
import { JAVA_25, type JavaVersion } from '../shared/protocol';

export type DoomLaunchConfig = {
  javaVersion: JavaVersion;
  kind: 'jar';
  mainClass: string;
  args: string[];
  runtimeApp: GuiRuntimeApp;
};

export const DOOM_LAUNCH_CONFIG: DoomLaunchConfig = {
  javaVersion: JAVA_25,
  kind: 'jar',
  mainClass: 'org.ristretto.jpc.RistrettoJpcLauncher',
  args: ['--doom'],
  runtimeApp: {
    id: 'jpc',
    filename: 'jpc.jar',
    label: 'JPC x86 Emulator',
  },
};
