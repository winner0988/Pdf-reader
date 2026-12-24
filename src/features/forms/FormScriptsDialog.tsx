// The question before a form's scripts run (#908, ADR 0021). Declining is the default: it has the
// focus, and Escape or a click outside means the same.

import { useRef } from "react";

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

type FormScriptsDialogProps = {
  open: boolean;
  onAnswer: (run: boolean) => void;
};

export function FormScriptsDialog({ open, onAnswer }: FormScriptsDialogProps) {
  const declineRef = useRef<HTMLButtonElement>(null);
  return (
    <Dialog open={open} onOpenChange={(isOpen) => !isOpen && onAnswer(false)}>
      <DialogContent showCloseButton={false} initialFocus={declineRef} className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.question}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" onClick={() => onAnswer(true)}>
            {t.run}
          </Button>
          <Button ref={declineRef} onClick={() => onAnswer(false)}>
            {t.decline}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
