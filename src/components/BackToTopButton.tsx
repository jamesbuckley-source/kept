import { useCallback, useEffect, useState, type RefObject } from "react";
import { IconArrowUp } from "./icons";

/**
 * Floating circular "Back to Top" button anchored to the bottom-right of a
 * scrollable clip container. Appears once the user has scrolled past the first
 * half-page (`scrollTop > clientHeight * 0.5`).
 */
export function BackToTopButton({
  scrollRef,
  itemCount,
}: {
  scrollRef: RefObject<HTMLDivElement | null>;
  /** Re-evaluates visibility when the list changes length or resets. */
  itemCount: number;
}) {
  const [visible, setVisible] = useState(false);

  const check = useCallback(() => {
    const el = scrollRef.current;
    if (!el) {
      setVisible(false);
      return;
    }
    const threshold = el.clientHeight * 0.5;
    setVisible(threshold > 0 && el.scrollTop > threshold);
  }, [scrollRef]);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) {
      setVisible(false);
      return;
    }
    check();
    el.addEventListener("scroll", check, { passive: true });
    const observer = new ResizeObserver(check);
    observer.observe(el);
    return () => {
      el.removeEventListener("scroll", check);
      observer.disconnect();
    };
  }, [scrollRef, check, itemCount]);

  if (!visible) return null;

  const scrollToTop = () => {
    const el = scrollRef.current;
    if (!el) return;
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    el.scrollTo({ top: 0, behavior: reduced ? "auto" : "smooth" });
  };

  return (
    <button
      type="button"
      onClick={scrollToTop}
      title="Back to top"
      aria-label="Back to top"
      className="absolute right-4 bottom-4 z-20 flex size-8 items-center justify-center rounded-full border border-edge bg-panel-2/95 text-ink-dim shadow-md backdrop-blur-sm transition-colors hover:border-accent hover:bg-panel-3 hover:text-ink"
    >
      <IconArrowUp className="size-4" />
    </button>
  );
}
