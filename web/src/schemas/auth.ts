import * as v from "valibot"
import { email } from "./common"

export const LoginSchema = v.object({
  email,
  password: v.pipe(v.string(), v.nonEmpty("Password is required"))
})

/** Server minimum is 10 characters. */
export const PasswordField = v.pipe(v.string(), v.minLength(10, "Use at least 10 characters"))

export const RegisterSchema = v.object({
  display_name: v.pipe(v.string(), v.trim()),
  email,
  password: PasswordField
})

export const PasswordChangeSchema = v.pipe(
  v.object({
    current_password: v.pipe(v.string(), v.nonEmpty("Enter your current password")),
    new_password: PasswordField,
    confirm: v.string()
  }),
  v.forward(
    v.check(i => i.new_password === i.confirm, "Passwords do not match"),
    ["confirm"]
  )
)
