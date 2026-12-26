import { Empty } from "~/components/states"
export default function NotFound() {
  return (
    <Empty title="Page not found" hint="That address does not exist.">
      <a href="/" class="text-sm underline underline-offset-4">Back to overview</a>
    </Empty>
  )
}
