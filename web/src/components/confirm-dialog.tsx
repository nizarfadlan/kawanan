import { createSignal, Show } from "solid-js"
import type { JSX } from "@solidjs/web"
import { Button } from "~/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "~/components/ui/dialog"
import { Input } from "~/components/ui/input"
import { Label } from "~/components/ui/label"

/**
 * Confirmation dialog. With `requireText` the user must type that exact text first
 * (used for live trading, where the account label has to be typed).
 */
export function ConfirmDialog(props: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description: JSX.Element
  confirmLabel: string
  onConfirm: () => void
  pending?: boolean
  destructive?: boolean
  requireText?: string
  children?: JSX.Element
}) {
  const [typed, setTyped] = createSignal("")
  const ready = () => !props.requireText || typed() === props.requireText
  return (
    <Dialog
      open={props.open}
      onOpenChange={(o: boolean) => {
        if (!o) setTyped("")
        props.onOpenChange(o)
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{props.title}</DialogTitle>
          <DialogDescription>{props.description}</DialogDescription>
        </DialogHeader>
        {props.children}
        <Show when={props.requireText}>
          <div class="space-y-1.5">
            <Label for="confirm-text">
              Type <span class="font-mono font-semibold">{props.requireText}</span> to confirm
            </Label>
            <Input id="confirm-text" value={typed()} onValueChange={setTyped} autocomplete="off" />
          </div>
        </Show>
        <DialogFooter>
          <Button variant="outline" onClick={() => props.onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            variant={props.destructive ? "destructive" : "default"}
            disabled={!ready() || props.pending}
            onClick={() => props.onConfirm()}
          >
            {props.pending ? "Working…" : props.confirmLabel}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
