/**
 * What a failed page load means for the person looking at it.
 *
 * Every dashboard page used to turn any failure into the same red box carrying the raw
 * error text ("insufficient permissions", "Request failed with status 502", or nothing at
 * all when the gateway was down), and several then rendered their empty state underneath
 * it - "No budgets set, spend is uncapped" - which is false when the list simply failed
 * to load. The gateway's answers mean different things and need different next steps:
 *
 * - `plan` - HTTP 403 `plan_restricted` (or 402): the plan does not include this; the next
 *   step is upgrading (`UpgradeRequired`).
 * - `forbidden` - any other 403: the person's role does not include this; the next step is
 *   asking an owner or admin, so it is a notice, not an error.
 * - `signed_out` - 401: the session ended; the next step is signing in again.
 * - `unreachable` - `fetch` itself rejected (a `TypeError`): the gateway could not be
 *   reached at all; retrying is the next step.
 * - `error` - anything else, with a retry. A 4xx's own message is client-safe
 *   (`AegisError::client_message`) and specific, so it is shown; a 5xx gets the page's
 *   sentence plus "try again", since its body is generic.
 *
 * Duck-typed on `{ status, type, message }` rather than importing `ApiError`, so it has no
 * imports and `lib/load-failure.test.mjs` can load it directly.
 */

export type LoadFailureKind = "plan" | "forbidden" | "signed_out" | "unreachable" | "error";

export interface LoadFailure {
  kind: LoadFailureKind;
  /** Plain-language sentence for the page. Never a stack trace or a bare status code. */
  message: string;
}

interface ApiErrorLike {
  status: number;
  type?: string;
  message?: string;
}

function isApiErrorLike(caught: unknown): caught is ApiErrorLike {
  return (
    typeof caught === "object" &&
    caught !== null &&
    "status" in caught &&
    typeof (caught as { status: unknown }).status === "number"
  );
}

/** `apiRequest`'s placeholder when an error response had no JSON body (a proxy 502). */
const STATUS_ONLY = /^Request failed with status \d+$/;

export function describeLoadFailure(caught: unknown, fallback: string): LoadFailure {
  if (isApiErrorLike(caught)) {
    const message = caught.message?.trim() ?? "";
    if (caught.status === 401) {
      return {
        kind: "signed_out",
        message: "Your session has ended. Sign in again to pick up where you left off.",
      };
    }
    if (caught.type === "plan_restricted" || caught.status === 402) {
      return { kind: "plan", message: message || "Your current plan does not include this." };
    }
    if (caught.status === 403) {
      return {
        kind: "forbidden",
        message:
          "Your role in this organisation doesn't include this. An owner or admin can change your role on Projects & People.",
      };
    }
    // A server-side failure says what failed, in the page's own words, whatever the body
    // carried: the gateway's 5xx sentence ("An internal error occurred. If this persists,
    // contact support with the request id.") named neither the page nor a request id the
    // dashboard ever shows.
    if (caught.status >= 500) {
      return { kind: "error", message: `${fallback} The service had a problem - try again in a moment.` };
    }
    if (!message || STATUS_ONLY.test(message)) {
      return { kind: "error", message: fallback };
    }
    return { kind: "error", message };
  }
  // fetch() rejects with a TypeError ("Failed to fetch", "Load failed", "NetworkError…")
  // when nothing answered at all: the gateway is down, the network is, or the address is
  // wrong. None of that is in the person's power except trying again.
  if (caught instanceof TypeError) {
    return {
      kind: "unreachable",
      message: `${fallback} Aegis could not be reached - check your connection and try again.`,
    };
  }
  return { kind: "error", message: fallback };
}
