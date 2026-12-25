/** Studio segmented tabs and filters over a page. One of `options` is `value`. */
export default function Tabs<T extends string>({
  options,
  value,
  onChange,
  label,
  className = "",
}: {
  options: [T, string][];
  value: T;
  onChange: (v: T) => void;
  label?: string;
  className?: string;
}) {
  return (
    <div role="tablist" aria-label={label} className={`s-seg w-fit max-w-full overflow-x-auto ${className}`}>
      {options.map(([key, text]) => (
        <button key={key} type="button" role="tab" aria-selected={value === key} className={value === key ? "on" : ""} onClick={() => onChange(key)}>
          {text}
        </button>
      ))}
    </div>
  );
}
