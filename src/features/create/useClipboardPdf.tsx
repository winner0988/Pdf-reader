// Making a PDF of what the user copied (B10-02). There is nothing to choose, so the command starts
// it at once: the main process reads the clipboard that one time, asks where the PDF goes, and has
// it made. The dialog says that it is at work, and stays only to say why there is no PDF. What was
// copied never comes here.

import { type ReactNode, useRef, useState } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { CreateApi } from "@/features/create/api";
import { clipboardFailure } from "@/features/create/messages";
import { strings } from "@/i18n";

type State = { phase: "idle" } | { phase: "running" } | { phase: "failed"; problem: string };

/** `start` for the command, and the `dialog` to render. */
export function useClipboardPdf(
  api: CreateApi | undefined,
  /** Told once the PDF is made (and open in a tab). */
  onFinished: (message: string) => void,
): { start: () => void; dialog: ReactNode } {
  const t = strings.createClipboard;
  const [state, setState] = useState<State>({ phase: "idle" });
  const running = useRef(false);

  const start = () => {
    if (!api || running.current) return;
    running.current = true;
    setState({ phase: "running" });
    api
      .createPdfFromClipboard()
      .then(
        (created) => {
          // Null: the user closed the save dialog, which is an answer; there is nothing to go back to.
          setState({ phase: "idle" });
          if (created) onFinished(strings.create.done(created.pages));
        },
        (failure: unknown) => setState({ phase: "failed", problem: clipboardFailure(failure) }),
      )
      .finally(() => {
        running.current = false;
      });
  };

  const dialog = (
    <Dialog
      open={state.phase !== "idle"}
      onOpenChange={(next) => {
        if (!next && state.phase === "failed") setState({ phase: "idle" });
      }}
    >
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.description}</DialogDescription>
        </DialogHeader>
        {state.phase === "running" && (
          <p role="status" className="text-sm">
            {strings.create.running}
          </p>
        )}
        {state.phase === "failed" && (
          <p role="alert" className="text-sm text-destructive">
            {state.problem}
          </p>
        )}
        <DialogFooter>
          <Button
            variant="outline"
            disabled={state.phase === "running"}
            onClick={() => setState({ phase: "idle" })}
          >
            {t.close}
          </Button>
          <Button disabled={state.phase === "running"} onClick={start}>
            {t.again}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );

  return { start, dialog };
}
