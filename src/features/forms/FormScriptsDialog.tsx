// The question before a form's scripts run (#908, ADR 0021). Declining is the default: it has the
// focus, and Escape means the same. It can open while the user fills in the form, so a key or
// click that was meant for the form must not answer it.

import { useCallback, useEffect, useRef, type ComponentProps } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { strings } from "@/i18n";

const t = strings.forms.scripts;

/** An answer counts this long after the question appeared, and after the last key it ignored. */
export const ANSWER_DELAY_MS = 500;

type FormScriptsDialogProps = {
  open: boolean;
  onAnswer: (run: boolean) => void;
  /** What gets the focus with the answer. */
  finalFocus?: ComponentProps<typeof DialogContent>["finalFocus"];
};

export function FormScriptsDialog({ open, onAnswer, finalFocus }: FormScriptsDialogProps) {
  const declineRef = useRef<HTMLButtonElement>(null);
  const ignoredUntil = useRef(0);
  useEffect(() => {
    if (open) ignoredUntil.current = performance.now() + ANSWER_DELAY_MS;
  }, [open]);
  const choose = useCallback(
    (run: boolean) => {
      if (performance.now() >= ignoredUntil.current) onAnswer(run);
    },
    [onAnswer],
  );
  return (
    // A click outside does not answer: it may have been on its way to the next field.
    <Dialog open={open} disablePointerDismissal onOpenChange={(isOpen) => !isOpen && choose(false)}>
      <DialogContent
        showCloseButton={false}
        initialFocus={declineRef}
        finalFocus={finalFocus}
        className="sm:max-w-md"
        onKeyDownCapture={(event) => {
          const now = performance.now();
          if (now >= ignoredUntil.current) return;
          ignoredUntil.current = now + ANSWER_DELAY_MS;
          event.preventDefault();
        }}
      >
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.question}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" onClick={() => choose(true)}>
            {t.run}
          </Button>
          <Button ref={declineRef} onClick={() => choose(false)}>
            {t.decline}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
