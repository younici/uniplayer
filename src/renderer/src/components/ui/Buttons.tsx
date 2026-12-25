import type { ButtonHTMLAttributes, ReactNode } from "react";
import Icon, { type IconName } from "./Icon";

export type ButtonVariant = "primary" | "secondary" | "ghost" | "danger";

type Base = ButtonHTMLAttributes<HTMLButtonElement> & { children?: ReactNode };

export interface ButtonProps extends Base {
  variant?: ButtonVariant;
}

const VARIANT_CLASS: Record<ButtonVariant, string> = {
  primary: "s-btn pri",
  secondary: "s-btn",
  ghost:
    "inline-flex h-[28px] items-center justify-center gap-[7px] rounded-[var(--r2)] px-3 text-[12px] font-medium whitespace-nowrap text-muted transition-colors hover:bg-[var(--s-hover)] hover:text-text disabled:opacity-50",
  danger: "s-btn danger",
};

/** Studio button with `primary`, `secondary`, `ghost`, and `danger` variants. */
export function Button({ variant = "secondary", className = "", type = "button", children, ...rest }: ButtonProps) {
  return (
    <button type={type} className={`${VARIANT_CLASS[variant]} ${className}`} {...rest}>
      {children}
    </button>
  );
}

/** Primary action button (Studio `.s-btn.pri`). */
export function MarkerButton({ className = "", children, ...rest }: Base) {
  return (
    <Button variant="primary" className={className} {...rest}>
      {children}
    </Button>
  );
}

/** Secondary action button (Studio `.s-btn`), or destructive when `danger` is set. */
export function PaperButton({ danger = false, className = "", children, ...rest }: Base & { danger?: boolean }) {
  return (
    <Button variant={danger ? "danger" : "secondary"} className={className} {...rest}>
      {children}
    </Button>
  );
}

/** Studio 32px icon button; `label` is its accessible name and tooltip. `on` highlights it in the accent colour. */
export function IconButton({
  icon,
  label,
  on = false,
  filled = false,
  size = 20,
  className = "",
  ...rest
}: Base & { icon: IconName; label: string; on?: boolean; filled?: boolean; size?: number }) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      aria-pressed={rest["aria-pressed"]}
      className={`relative grid h-8 w-8 shrink-0 place-items-center rounded-md transition-colors hover:bg-[var(--s-hover)] disabled:opacity-35 ${on ? "text-[var(--accent)]" : "text-muted hover:text-text"} ${className}`}
      {...rest}
    >
      <Icon name={icon} size={size} filled={filled} />
    </button>
  );
}
