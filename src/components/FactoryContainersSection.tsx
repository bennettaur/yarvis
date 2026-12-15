import { useCallback, useEffect, useState } from "react";
import {
  type ContainerImage,
  type ContainerImageOutput,
  type ContainerStatus,
  checkContainerImage,
  FRESHNESS_LABELS,
  getContainerImageOutput,
  getContainerStatus,
  type ImageFreshness,
  rebuildContainerImage,
} from "../lib/factoryContainers";
import { listRepos, type Repo, repoContainerBuilds } from "../lib/repos";

/** How often the section re-reads while an image is building. */
const BUILDING_POLL_MS = 5000;

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function Fact({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex gap-2 text-xs">
      <span className="w-36 shrink-0 text-zinc-500">{label}</span>
      <span className="text-zinc-300">{value}</span>
    </div>
  );
}

function statusText(image: ContainerImage | undefined): string {
  if (!image) return "Not built yet";
  if (image.status === "building") return "Building…";
  if (image.status === "failed") return image.tag ? "Last rebuild failed" : "Build failed";
  return "Built";
}

function ImageRow({
  title,
  image,
  repoId,
  canBuild,
  onChanged,
}: {
  title: string;
  image: ContainerImage | undefined;
  /** `null` for the base image. */
  repoId: string | null;
  canBuild: boolean;
  onChanged: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [freshness, setFreshness] = useState<ImageFreshness | null>(null);
  const [output, setOutput] = useState<ContainerImageOutput | null>(null);
  const building = image?.status === "building";
  const finishedAt = image?.finishedAt;

  // Output read for one build is stale once another finishes.
  useEffect(() => {
    if (finishedAt !== undefined) setOutput(null);
  }, [finishedAt]);

  const act = async (action: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="rounded-lg border border-zinc-800 p-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="text-sm text-zinc-200">{title}</div>
          <div className="text-xs text-zinc-500">{statusText(image)}</div>
        </div>
        <div className="flex gap-2">
          <button
            type="button"
            disabled={!canBuild || busy || building}
            onClick={() =>
              void act(async () => {
                setFreshness(await checkContainerImage(repoId));
              })
            }
            className="rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-40"
          >
            Check
          </button>
          <button
            type="button"
            disabled={!canBuild || busy || building}
            onClick={() =>
              void act(async () => {
                await rebuildContainerImage(repoId);
                setFreshness(null);
                onChanged();
              })
            }
            className="rounded-md bg-zinc-700 px-2 py-1 text-xs text-zinc-100 hover:bg-zinc-600 disabled:opacity-40"
          >
            Rebuild
          </button>
        </div>
      </div>
      {image?.tag && <Fact label="Image" value={image.tag} />}
      {image?.baseCommit && <Fact label="Built from" value={image.baseCommit.slice(0, 12)} />}
      {image?.finishedAt && (
        <Fact label="Finished" value={new Date(image.finishedAt).toLocaleString()} />
      )}
      {freshness && (
        <p className="mt-2 text-xs text-zinc-400">
          {FRESHNESS_LABELS[freshness.state]}
          {freshness.commit ? ` (default branch at ${freshness.commit.slice(0, 12)})` : ""}.
        </p>
      )}
      {image?.status === "failed" && (
        <p className="mt-2 text-xs text-red-400">The last build failed.</p>
      )}
      {error && <p className="mt-2 text-xs text-red-400">{error}</p>}
      {image?.finishedAt && !building && (
        <div className="mt-2">
          {output ? (
            <>
              {output.error && <p className="text-xs text-red-400">{output.error}</p>}
              {output.output && (
                <pre className="mt-1 max-h-64 overflow-auto whitespace-pre-wrap rounded bg-zinc-950 p-2 text-[11px] text-zinc-400">
                  {output.output}
                </pre>
              )}
            </>
          ) : (
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                void act(async () => {
                  setOutput(await getContainerImageOutput(repoId));
                })
              }
              className="text-xs text-zinc-500 underline hover:text-zinc-300"
            >
              Show build output
            </button>
          )}
        </div>
      )}
    </div>
  );
}

/** Settings for the factory's container builders: whether this Mac can run
 *  them, and the images they run from. */
export default function FactoryContainersSection() {
  const [status, setStatus] = useState<ContainerStatus | null>(null);
  const [repos, setRepos] = useState<Repo[]>([]);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [next, all] = await Promise.all([getContainerStatus(), listRepos()]);
      setStatus(next);
      setRepos(all);
      setError(null);
    } catch (e) {
      setError(errorText(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const building = status?.images.some((i) => i.status === "building") ?? false;
  useEffect(() => {
    if (!building) return;
    const timer = setInterval(() => void load(), BUILDING_POLL_MS);
    return () => clearInterval(timer);
  }, [building, load]);

  const runtime = status?.runtime;
  const ready = runtime ? runtime.problems.length === 0 : false;
  const image = (key: string) => status?.images.find((i) => i.key === key);
  const containerRepos = repos.filter(repoContainerBuilds);

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Container builders
      </h2>
      <p className="mb-3 text-xs text-zinc-500">
        Container builders run in a Linux VM through Apple&apos;s <code>container</code> CLI, from a
        base image and a layer per repo that Yarvis builds here. A repo&apos;s layer runs its
        container setup script and fetches its dependencies from its default branch, with the
        network on.
      </p>
      {error && <p className="mb-2 text-xs text-red-400">{error}</p>}
      {runtime && (
        <div className="mb-4 space-y-1">
          <Fact label="Architecture" value={runtime.architecture ?? "unknown"} />
          <Fact label="macOS" value={runtime.macosVersion ?? "unknown"} />
          <Fact label="container CLI" value={runtime.containerVersion ?? "not installed"} />
          <Fact
            label="container service"
            value={runtime.systemRunning ? "running" : "not running"}
          />
          <Fact label="Claude Code" value={runtime.claudeVersion ?? "not found"} />
          {runtime.problems.length > 0 && (
            <ul className="mt-2 list-disc space-y-1 pl-5 text-xs text-amber-400">
              {runtime.problems.map((p) => (
                <li key={p}>{p}</li>
              ))}
            </ul>
          )}
        </div>
      )}
      {status && (
        <div className="space-y-3">
          <ImageRow
            title="Base image"
            image={image("base")}
            repoId={null}
            canBuild={ready}
            onChanged={() => void load()}
          />
          {containerRepos.length === 0 ? (
            <p className="text-xs text-zinc-500">
              No repo builds in a container yet, so there are no repo layers.
            </p>
          ) : (
            containerRepos.map((r) => (
              <ImageRow
                key={r.id}
                title={`${r.owner}/${r.repo}`}
                image={image(`repo:${r.id}`)}
                repoId={r.id}
                canBuild={ready}
                onChanged={() => void load()}
              />
            ))
          )}
        </div>
      )}
    </section>
  );
}
