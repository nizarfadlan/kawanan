import { createForm, Form } from "@formisch/solid/v2"
import { FieldGroup } from "~/components/ui/field"
import { Button } from "~/components/ui/button"
import { AuthLayout } from "~/components/auth-layout"
import { TextField } from "~/components/form-fields"
import { useLogin } from "~/api/queries"
import { LoginSchema } from "~/schemas/auth"

export default function Login() {
  const form = createForm({ schema: LoginSchema, initialInput: { email: "", password: "" } })
  const login = useLogin()
  return (
    <AuthLayout title="Sign in" description="Welcome back to your research desk.">
      <Form of={form} onSubmit={out => login.mutate(out)} class="space-y-5">
        <FieldGroup>
          <TextField form={form} path={["email"]} label="Email" type="email" autocomplete="email" />
          <TextField form={form} path={["password"]} label="Password" type="password" autocomplete="current-password" />
        </FieldGroup>
        <Button type="submit" class="w-full" disabled={login.isPending}>
          {login.isPending ? "Signing in…" : "Sign in"}
        </Button>
        <p class="text-center text-sm text-muted-foreground">
          No account yet? <a href="/register" class="text-foreground underline underline-offset-4">Create one</a>
        </p>
      </Form>
    </AuthLayout>
  )
}
