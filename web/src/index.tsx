import { render } from "@solidjs/web"
import { MutationCache, QueryClient, QueryClientProvider } from "@tanstack/solid-query"
import { toast } from "solid-sonner"
import { Toaster } from "~/components/ui/sonner"
import { errorMessage } from "~/api/client"
import { Root } from "~/root"
import { Router } from "~/router"
import "./App.css"

const client = new QueryClient({
  defaultOptions: { queries: { staleTime: 15_000, refetchOnWindowFocus: false, retry: 1 } },
  mutationCache: new MutationCache({ onError: e => void toast.error(errorMessage(e)) })
})

render(
  () => (
    <QueryClientProvider client={client}>
      <Router>{props => <Root>{props.children}</Root>}</Router>
      <Toaster position="bottom-right" />
    </QueryClientProvider>
  ),
  document.getElementById("root")!
)
