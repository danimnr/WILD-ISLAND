export type FontId = 'nunito' | 'segoe' | 'inter' | 'jetbrains' | 'arial' | 'georgia' | 'trebuchet' | 'consolas';
export type FullscreenMode = 'hide' | 'strip';
export type Activation = 'hover' | 'click';

export type Appearance = {
  width: number;
  height: number;
  color: number;
  blur: boolean;
  font: FontId;
  auto_hide: boolean;
  activation: Activation;
  fullscreen: FullscreenMode;
};

export const fonts: ReadonlyArray<{ id: FontId; label: string; family: string }> = [
  { id: 'nunito', label: 'Nunito', family: "'Nunito Variable', ui-rounded, 'Segoe UI', sans-serif" },
  { id: 'inter', label: 'Inter', family: "'Inter Variable', 'Segoe UI', sans-serif" },
  { id: 'jetbrains', label: 'JetBrains Mono', family: "'JetBrains Mono Variable', Consolas, monospace" },
  { id: 'segoe', label: 'Segoe UI', family: "'Segoe UI Variable', 'Segoe UI', sans-serif" },
  { id: 'arial', label: 'Arial', family: 'Arial, sans-serif' },
  { id: 'georgia', label: 'Georgia', family: 'Georgia, serif' },
  { id: 'trebuchet', label: 'Trebuchet MS', family: "'Trebuchet MS', sans-serif" },
  { id: 'consolas', label: 'Consolas', family: 'Consolas, monospace' },
];

export const defaultAppearance: Appearance = {
  width: 380, height: 42, color: 0, blur: false, font: 'nunito', auto_hide: false, activation: 'hover', fullscreen: 'hide',
};

export function isFontId(value: unknown): value is FontId {
  return typeof value === 'string' && fonts.some((font) => font.id === value);
}

export const hex = (color: number): string => `#${color.toString(16).padStart(6, '0')}`;

/** Presets: bar colour + accent ('auto' derives the accent from the bar colour). */
export const presets: ReadonlyArray<{ id: string; label: string; color: number; accent: string }> = [
  { id: 'negro', label: 'Negro', color: 0x000000, accent: 'auto' },
  { id: 'grafito', label: 'Grafito', color: 0x1c1d22, accent: '#9ad7ff' },
  { id: 'medianoche', label: 'Medianoche', color: 0x0b1026, accent: '#9db4ff' },
  { id: 'bosque', label: 'Bosque', color: 0x0a1a13, accent: '#8fe3b0' },
  { id: 'frambuesa', label: 'Frambuesa', color: 0x1f0a15, accent: '#ff7aa8' },
  { id: 'ambar', label: 'Ámbar', color: 0x1a1205, accent: '#ffc46b' },
  { id: 'perla', label: 'Perla', color: 0xf2eeea, accent: '#3d3a8f' },
];
