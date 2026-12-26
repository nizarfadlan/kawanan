import { createForm, Form } from "@formisch/solid/v2"
import { FieldGroup } from "~/components/ui/field"
import { Button } from "~/components/ui/button"
import { AuthLayout } from "~/components/auth-layout"
import { TextField } from "~/components/form-fields"
import { useRegister } from "~/api/queries"
import { RegisterSchema } from "~/schemas/auth"

export default function Register() {
  const form = createForm({ schema: RegisterSchema, initialInput: { display_name: "", email: "", password: "" } })
  const register = useRegister()
  return (
    <AuthLayout title="Create account" description="The first account becomes the admin. Later sign-ups need KWN_ALLOW_SIGNUP=true.">
      <Form of={form} onSubmit={out => register.mutate({ ...out, display_name: out.display_name || null })} class="space-y-5">
        <FieldGroup>
          <TextField form={form} path={["display_name"]} label="Name (optional)" autocomplete="name" />
          <TextField form={form} path={["email"]} label="Email" type="email" autocomplete="email" />
          <TextField form={form} path={["password"]} label="Password" type="password" autocomplete="new-password" hint="At least 10 characters" />
        </FieldGroup>
        <Button type="submit" class="w-full" disabled={register.isPending}>
          {register.isPending ? "Creating…" : "Create account"}
        </Button>
        <p class="text-center text-sm text-muted-foreground">
          Already registered? <a href="/login" class="text-foreground underline underline-offset-4">Sign in</a>
        </p>
      </Form>
    </AuthLayout>
  )
}
