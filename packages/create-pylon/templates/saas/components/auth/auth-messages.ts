import { ApiError } from "@pylonsync/client";

/** The message to show for a failed sign-in or sign-up. */
export function messageFor(err: unknown): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case "INVALID_CREDENTIALS":
        return "The email or the password is not correct.";
      case "USER_EXISTS":
      case "EMAIL_TAKEN":
        return "An account with this email exists. Sign in.";
      case "WEAK_PASSWORD":
        return "Use a password with at least 10 characters.";
      case "PWNED_PASSWORD":
        return "This password is in a known data breach. Use a different password.";
      case "RATE_LIMITED":
        return "Too many attempts. Wait one minute, then try again.";
      default:
        return err.message;
    }
  }
  if (err instanceof Error) return err.message;
  return "Sign-in failed. Try again.";
}
