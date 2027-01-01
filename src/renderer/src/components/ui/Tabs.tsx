import type { KeyboardEvent } from "react";

/** Studio segmented tabs and filters over a page. One of `options` is `value`. */
export default function Tabs<T extends string>({
  options,
  value,
  onChange,
  label,
  className = "",
  panelId,
}: {
  options: [T, string][];
  value: T;
  onChange: (v: T) => void;
  label?: string;
  className?: string;
  /** Enables keyboard navigation and associates the tabs with a shared panel. */
  panelId?: string;
}) {
  const onTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    if (!panelId || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const count = options.length;
    let next: number;
    switch (event.key) {
      case "ArrowLeft": next = (index + count - 1) % count; break;
      case "ArrowRight": next = (index + 1) % count; break;
      case "Home": next = 0; break;
      case "End": next = count - 1; break;
      default: return;
    }
    event.preventDefault();
    const option = options[next];
    if (!option) return;
    const [key] = option;
    onChange(key);
    const target = document.getElementById(`${panelId}-${key}`);
    target?.focus({ preventScroll: true });
    target?.scrollIntoView({ block: "nearest", inline: "nearest" });
  };

  return (
    <div role="tablist" aria-label={label} className={`s-seg w-fit max-w-full overflow-x-auto ${className}`}>
      {options.map(([key, text], index) => (
        <button
          key={key}
          type="button"
          role="tab"
          id={panelId ? `${panelId}-${key}` : undefined}
          aria-controls={panelId}
          aria-selected={value === key}
          tabIndex={panelId && value !== key ? -1 : undefined}
          className={value === key ? "on" : ""}
          onClick={() => onChange(key)}
          onKeyDown={panelId ? (event) => onTabKeyDown(event, index) : undefined}
        >
          {text}
        </button>
      ))}
    </div>
  );
}
