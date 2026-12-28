export interface Microphone {
  id: string;
  label: string;
}
export function listMicrophones(): Promise<Microphone[]>;
export function openMicrophone(id: string): Promise<MediaStream>;
