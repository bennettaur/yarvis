import { useEffect, useId, useMemo, useState } from "react";

// An empty branch value means "cut a fresh branch" rather than checking one out.
const NEW_BRANCH_LABEL = "New branch";

type BranchList = string[] | "loading" | "error";

export type BranchOption = { label: string; value: string };

/**
 * Builds the option list for a search: the "New branch" reset followed by the
 * branches matching it (case-insensitive substring). An empty search lists all.
 */
export function filterBranches(branches: BranchList, search: string): BranchOption[] {
  const list = Array.isArray(branches) ? branches : [];
  const normalized = search.trim().toLowerCase();
  const matches = normalized ? list.filter((b) => b.toLowerCase().includes(normalized)) : list;
  return [
    { label: NEW_BRANCH_LABEL, value: "" },
    ...matches.map((branch) => ({ label: branch, value: branch })),
  ];
}

/**
 * A branch field that takes any name, suggesting the repo's remote branches as
 * the user types. It stays usable while the list loads or after it fails: the
 * typed name is the value, and the server finds out whether it exists. "" means
 * "New branch".
 */
export default function BranchCombobox({
  branches,
  value,
  onChange,
}: {
  branches: BranchList;
  value: string;
  onChange: (value: string) => void;
}) {
  // False until the user types, so reopening on a picked branch lists them all.
  const [hasTyped, setHasTyped] = useState(false);
  const [open, setOpen] = useState(false);
  // -1 highlights nothing, so Enter keeps what was typed.
  const [highlight, setHighlight] = useState(-1);
  // Unique per instance so multiple repos rendering the form don't collide on
  // the same DOM id for the aria-controls / active-descendant wiring.
  const listId = useId();
  const optionId = (index: number) => `${listId}-opt-${index}`;
  const listShown = open && Array.isArray(branches);

  const options = useMemo(
    () => filterBranches(branches, hasTyped ? value : ""),
    [branches, hasTyped, value],
  );

  // Scroll the highlighted option into view when keyboard navigation moves it
  // past the listbox's fixed-height scroll window.
  useEffect(() => {
    if (open)
      document.getElementById(`${listId}-opt-${highlight}`)?.scrollIntoView({ block: "nearest" });
  }, [open, highlight, listId]);

  const openList = () => {
    setOpen(true);
    setHasTyped(false);
    setHighlight(-1);
  };

  const commit = (next: string) => {
    onChange(next);
    setHasTyped(false);
    setOpen(false);
  };

  const onKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (!open && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      openList();
      return;
    }
    // A hidden list takes no highlight, or Enter would pick a row once it arrives.
    if (e.key === "ArrowDown" && listShown) {
      e.preventDefault();
      setHighlight((index) => Math.min(index + 1, options.length - 1));
    } else if (e.key === "ArrowUp" && listShown) {
      e.preventDefault();
      setHighlight((index) => Math.max(index - 1, 0));
    } else if (e.key === "Enter") {
      e.preventDefault();
      const picked = listShown ? options[highlight] : undefined;
      if (picked) commit(picked.value);
      else setOpen(false);
    } else if (e.key === "Escape") {
      setOpen(false);
    }
  };

  // filterBranches always prepends the "New branch" reset, so a lone option
  // means the search matched none of the available branches.
  const noMatches = options.length === 1;

  return (
    <div className="relative flex-1">
      <input
        type="text"
        role="combobox"
        aria-expanded={listShown}
        aria-controls={listId}
        aria-autocomplete="list"
        aria-activedescendant={listShown && highlight >= 0 ? optionId(highlight) : undefined}
        value={value}
        placeholder={NEW_BRANCH_LABEL}
        aria-label="Branch to start the new worktree from"
        onFocus={openList}
        // Options commit on mousedown with preventDefault, so a pick keeps focus
        // and never triggers this blur.
        onBlur={() => setOpen(false)}
        onChange={(e) => {
          onChange(e.target.value);
          setHasTyped(true);
          setOpen(true);
          setHighlight(-1);
        }}
        onKeyDown={onKeyDown}
        className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm outline-none focus:border-zinc-500"
      />
      {listShown && (
        <div
          id={listId}
          role="listbox"
          className="absolute z-10 mt-1 max-h-48 w-full overflow-auto rounded-md border border-zinc-700 bg-zinc-800 py-1 shadow-lg"
        >
          {options.map((option, index) => (
            <button
              key={option.value || "__new__"}
              id={optionId(index)}
              type="button"
              role="option"
              aria-selected={option.value === value}
              // Commit on mousedown so it fires before the input's blur.
              onMouseDown={(e) => {
                e.preventDefault();
                commit(option.value);
              }}
              onMouseEnter={() => setHighlight(index)}
              className={`block w-full px-2 py-1 text-left text-sm ${
                index === highlight ? "bg-zinc-700 text-zinc-100" : "text-zinc-300"
              } ${option.value === "" ? "italic text-zinc-400" : ""}`}
            >
              {option.label}
            </button>
          ))}
          {noMatches && <p className="px-2 py-1 text-sm text-zinc-500">No matching branches</p>}
        </div>
      )}
    </div>
  );
}
