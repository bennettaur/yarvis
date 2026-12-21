import { FACTORY_CACHE_KEYS, type FactoryFeedSkip, listFactoryFeedSkips } from "../../lib/factory";
import { useCachedResource } from "../../lib/resourceCache";
import type { FactoryLine } from "../../lib/settings";

const NO_SKIPS: FactoryFeedSkip[] = [];

/**
 * The issues each line's feeder last passed over, and why, so the user can see
 * why an issue they expected wasn't queued. Read only while a line has a
 * feeder.
 */
export default function FeedSkips({ lines }: { lines: FactoryLine[] }) {
  const fed = lines.filter((l) => l.feeder);
  const res = useCachedResource<FactoryFeedSkip[]>(
    fed.length > 0 ? FACTORY_CACHE_KEYS.feedSkips : null,
    listFactoryFeedSkips,
  );
  const skips = res.data ?? NO_SKIPS;
  if (fed.length === 0 || skips.length === 0) return null;
  return (
    <details className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-4 text-sm">
      <summary className="cursor-pointer text-zinc-300">
        Passed over by feeders ({skips.length})
      </summary>
      {fed.map((line) => {
        const mine = skips.filter((s) => s.lineId === line.id);
        if (mine.length === 0) return null;
        return (
          <section key={line.id} className="mt-3" data-feed-skips={line.id}>
            <h3 className="text-xs uppercase tracking-wide text-zinc-500">{line.name}</h3>
            <ul className="mt-1 space-y-1">
              {mine.map((skip) => (
                <li key={`${skip.repoId}#${skip.number}`} className="text-zinc-400">
                  <span className="font-mono text-zinc-300">#{skip.number}</span> {skip.title}
                  <span className="text-zinc-500"> — {skip.reason}</span>
                </li>
              ))}
            </ul>
          </section>
        );
      })}
    </details>
  );
}
