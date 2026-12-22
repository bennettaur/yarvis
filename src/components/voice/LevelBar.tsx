/** A bar that follows the microphone's loudness, so a dead mic shows as a flat one. */
export default function LevelBar({ level }: { level: number }) {
  // Normal speech rarely passes ~0.3, so scale it up or the bar barely moves.
  const shown = Math.min(1, level * 3);
  return <meter aria-label="Microphone level" value={shown} className="h-3 w-24" />;
}
