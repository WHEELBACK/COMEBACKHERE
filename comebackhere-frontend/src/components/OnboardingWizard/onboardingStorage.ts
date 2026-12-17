/**
 * Persistence for the onboarding wizard.
 *
 * Every localStorage access is wrapped in try/catch: in private browsing or
 * with storage blocked, reads fall back to "not completed" (so the wizard
 * simply shows again) and writes are dropped instead of crashing the app.
 */

export const ONBOARDING_STATE_KEY = "comebackhere_onboarding_state"
export const ONBOARDING_COMPLETED_KEY = "comebackhere_onboarding_completed"

export interface WizardState {
  currentStep: number
  walletAddress: string
  verified: boolean
  invoiceAmount: string
  invoiceRecipient: string
  invoiceCreated: boolean
}

export const INITIAL_WIZARD_STATE: WizardState = {
  currentStep: 0,
  walletAddress: "",
  verified: false,
  invoiceAmount: "",
  invoiceRecipient: "",
  invoiceCreated: false,
}

const WIZARD_STATE_KEYS = new Set<string>([
  "currentStep",
  "walletAddress",
  "verified",
  "invoiceAmount",
  "invoiceRecipient",
  "invoiceCreated",
])

export function parseWizardState(raw: string): WizardState | null {
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch (err) {
    console.warn("onboardingStorage: malformed wizard state JSON", err)
    return null
  }

  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    console.warn("onboardingStorage: wizard state must be a plain JSON object")
    return null
  }

  const record = parsed as Record<string, unknown>
  for (const key of Object.keys(record)) {
    if (!WIZARD_STATE_KEYS.has(key)) {
      console.warn("onboardingStorage: rejecting unexpected wizard state key", key)
      return null
    }
  }

  const state: WizardState = { ...INITIAL_WIZARD_STATE }

  if ("currentStep" in record) {
    if (
      typeof record.currentStep !== "number" ||
      !Number.isInteger(record.currentStep) ||
      record.currentStep < 0
    ) {
      return null
    }
    state.currentStep = record.currentStep
  }
  if ("walletAddress" in record) {
    if (typeof record.walletAddress !== "string") return null
    state.walletAddress = record.walletAddress
  }
  if ("verified" in record) {
    if (typeof record.verified !== "boolean") return null
    state.verified = record.verified
  }
  if ("invoiceAmount" in record) {
    if (typeof record.invoiceAmount !== "string") return null
    state.invoiceAmount = record.invoiceAmount
  }
  if ("invoiceRecipient" in record) {
    if (typeof record.invoiceRecipient !== "string") return null
    state.invoiceRecipient = record.invoiceRecipient
  }
  if ("invoiceCreated" in record) {
    if (typeof record.invoiceCreated !== "boolean") return null
    state.invoiceCreated = record.invoiceCreated
  }

  return state
}

export function loadWizardState(): WizardState {
  try {
    const stored = window.localStorage.getItem(ONBOARDING_STATE_KEY)
    if (stored) {
      const validated = parseWizardState(stored)
      if (validated) {
        return validated
      }
      window.localStorage.removeItem(ONBOARDING_STATE_KEY)
    }
  } catch {
    // unreadable or corrupt state: start from the first step
  }
  return { ...INITIAL_WIZARD_STATE }
}

export function saveWizardState(state: WizardState): void {
  try {
    window.localStorage.setItem(ONBOARDING_STATE_KEY, JSON.stringify(state))
  } catch {
    // storage unavailable: progress lives only in memory
  }
}

export function clearWizardState(): void {
  try {
    window.localStorage.removeItem(ONBOARDING_STATE_KEY)
  } catch {
    // ignore storage errors
  }
}

export function isOnboardingComplete(): boolean {
  try {
    return window.localStorage.getItem(ONBOARDING_COMPLETED_KEY) === "true"
  } catch {
    return false
  }
}

export function markOnboardingComplete(): void {
  try {
    window.localStorage.setItem(ONBOARDING_COMPLETED_KEY, "true")
  } catch {
    // ignore storage errors: the wizard will show again next visit
  }
}
