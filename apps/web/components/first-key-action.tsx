"use client";

import { LinkButton } from "@/components/ui";
import { useAuth } from "@/lib/auth-context";

/**
 * The next step from an empty traffic state: traffic starts with an API key. Only owners
 * and admins create keys (`require_key_writer`); a member or viewer *requests* one from
 * the same page, so the button says what will actually happen when they get there.
 */
export function FirstKeyAction() {
  const { canManageKeys } = useAuth();
  return (
    <LinkButton href="/keys">
      {canManageKeys ? "Create an API key" : "Request an API key"}
    </LinkButton>
  );
}
