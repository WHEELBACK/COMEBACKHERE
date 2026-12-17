import test from "node:test"
import assert from "node:assert/strict"
import {
  INITIAL_WIZARD_STATE,
  ONBOARDING_STATE_KEY,
  loadWizardState,
  parseWizardState,
} from "./onboardingStorage.ts"

test("parseWizardState accepts valid partial and full wizard JSON payloads", () => {
  assert.deepEqual(
    parseWizardState(JSON.stringify({ currentStep: 2, verified: true, walletAddress: "GABC" })),
    {
      ...INITIAL_WIZARD_STATE,
      currentStep: 2,
      verified: true,
      walletAddress: "GABC",
    },
  )
})

test("parseWizardState rejects corrupted JSON and schema-mismatched payloads without throwing", () => {
  assert.equal(parseWizardState("{invalid"), null)
  assert.equal(parseWizardState("null"), null)
  assert.equal(parseWizardState("[1,2,3]"), null)
  assert.equal(parseWizardState(JSON.stringify({ currentStep: "2" })), null)
  assert.equal(parseWizardState(JSON.stringify({ currentStep: -1 })), null)
  assert.equal(parseWizardState(JSON.stringify({ verified: "yes" })), null)
  assert.equal(parseWizardState(JSON.stringify({ extraField: "injected" })), null)
})

test("loadWizardState evicts corrupted localStorage entries and falls back cleanly", () => {
  const store = new Map<string, string>([[ONBOARDING_STATE_KEY, "{broken-json"]])
  ;(globalThis as any).window = {
    localStorage: {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => store.set(k, v),
      removeItem: (k: string) => store.delete(k),
    },
  }

  const state = loadWizardState()
  assert.deepEqual(state, INITIAL_WIZARD_STATE)
  assert.equal(store.has(ONBOARDING_STATE_KEY), false)
})
