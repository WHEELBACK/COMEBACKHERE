import { useState, useEffect } from "react";
import "./OnboardingWizard.css";

type Step = "wallet" | "verify" | "invoice" | "dashboard";

const STEPS: { key: Step; title: string; description: string }[] = [
  {
    key: "wallet",
    title: "Connect Wallet",
    description: "Link your Stellar wallet to start accepting payments.",
  },
  {
    key: "verify",
    title: "Verify Address",
    description: "Confirm your Stellar address to enable payouts.",
  },
  {
    key: "invoice",
    title: "Create Invoice",
    description: "Set up your first invoice and share it with a customer.",
  },
  {
    key: "dashboard",
    title: "View Dashboard",
    description: "Explore your merchant dashboard and monitor activity.",
  },
];

interface OnboardingWizardProps {
  onComplete: () => void;
}

interface WizardState {
  currentStep: number;
  walletAddress: string;
  verified: boolean;
  invoiceAmount: string;
  invoiceRecipient: string;
  invoiceCreated: boolean;
}

const STORAGE_KEY = "comebackhere_onboarding_state";

const DEFAULT_WIZARD_STATE: WizardState = {
  currentStep: 0,
  walletAddress: "",
  verified: false,
  invoiceAmount: "",
  invoiceRecipient: "",
  invoiceCreated: false,
};

function isValidWizardState(value: unknown): value is WizardState {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return false;
  }
  const obj = value as Record<string, unknown>;
  return (
    typeof obj.currentStep === "number" &&
    Number.isInteger(obj.currentStep) &&
    obj.currentStep >= 0 &&
    obj.currentStep < STEPS.length &&
    typeof obj.walletAddress === "string" &&
    typeof obj.verified === "boolean" &&
    typeof obj.invoiceAmount === "string" &&
    typeof obj.invoiceRecipient === "string" &&
    typeof obj.invoiceCreated === "boolean"
  );
}

export function parseWizardState(raw: string | null): WizardState | null {
  if (!raw) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (e) {
    console.warn("OnboardingWizard: corrupted JSON in storage, resetting.", e);
    return null;
  }
  if (!isValidWizardState(parsed)) {
    console.warn("OnboardingWizard: unexpected wizard state shape in storage, resetting.");
    return null;
  }
  return parsed;
}

function loadState(): WizardState {
  if (typeof window === "undefined") {
    return { ...DEFAULT_WIZARD_STATE };
  }
  try {
    const stored = window.localStorage.getItem(STORAGE_KEY);
    if (stored) {
      const parsed = parseWizardState(stored);
      if (parsed) {
        return parsed;
      }
      window.localStorage.removeItem(STORAGE_KEY);
    }
  } catch (e) {
    console.error("Failed to load wizard state:", e);
  }
  return { ...DEFAULT_WIZARD_STATE };
}

function saveState(state: WizardState) {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
  } catch (e) {
    console.error("Failed to save wizard state:", e);
  }
}

export default function OnboardingWizard({ onComplete }: OnboardingWizardProps) {
  const initialState = loadState();
  const [currentStep, setCurrentStep] = useState(initialState.currentStep);
  const [walletAddress, setWalletAddress] = useState(initialState.walletAddress);
  const [verified, setVerified] = useState(initialState.verified);
  const [invoiceAmount, setInvoiceAmount] = useState(initialState.invoiceAmount);
  const [invoiceRecipient, setInvoiceRecipient] = useState(initialState.invoiceRecipient);
  const [invoiceCreated, setInvoiceCreated] = useState(initialState.invoiceCreated);
  const [error, setError] = useState<string | null>(null);

  // Persist state to localStorage whenever it changes
  useEffect(() => {
    const state: WizardState = {
      currentStep,
      walletAddress,
      verified,
      invoiceAmount,
      invoiceRecipient,
      invoiceCreated,
    };
    saveState(state);
  }, [currentStep, walletAddress, verified, invoiceAmount, invoiceRecipient, invoiceCreated]);

  const step = STEPS[currentStep];

  // Validation functions for each step
  function validateWalletStep(): boolean {
    return walletAddress.length > 0;
  }

  function validateVerifyStep(): boolean {
    return verified;
  }

  function validateInvoiceStep(): boolean {
    return invoiceCreated;
  }

  function canProceedToNext(): boolean {
    switch (currentStep) {
      case 0: // wallet
        return validateWalletStep();
      case 1: // verify
        return validateVerifyStep();
      case 2: // invoice
        return validateInvoiceStep();
      default:
        return true;
    }
  }

  function handleConnectWallet() {
    setError(null);
    if (typeof window !== "undefined" && (window as any).freighterApi) {
      (window as any).freighterApi
        .getPublicKey()
        .then((key: string) => {
          setWalletAddress(key);
          // Only advance when coming from this step — do not jump forward if
          // the user navigated back to re-inspect their wallet address.
          if (currentStep === 0) {
            setCurrentStep(1);
          }
        })
        .catch(() => setError("Failed to connect wallet. Is Freighter installed?"));
    } else {
      setError("Freighter wallet extension not detected. Please install it and try again.");
    }
  }

  function handleVerifyAddress() {
    setError(null);
    if (!walletAddress) {
      setError("No wallet connected. Go back and connect your wallet first.");
      return;
    }
    if (!walletAddress.startsWith("G") || walletAddress.length !== 56) {
      setError("Invalid Stellar address format.");
      return;
    }
    setVerified(true);
    // Only advance when coming from this step.
    if (currentStep === 1) {
      setCurrentStep(2);
    }
  }

  function handleCreateInvoice() {
    setError(null);
    const amount = parseFloat(invoiceAmount);
    if (!amount || amount <= 0) {
      setError("Enter a valid invoice amount greater than zero.");
      return;
    }
    if (!invoiceRecipient.trim()) {
      setError("Enter a recipient email or wallet address.");
      return;
    }
    setInvoiceCreated(true);
    // Only advance when coming from this step.
    if (currentStep === 2) {
      setCurrentStep(3);
    }
  }

  function handleNext() {
    if (!canProceedToNext()) {
      switch (currentStep) {
        case 0: // wallet
          setError("Please connect your wallet to proceed.");
          break;
        case 1: // verify
          setError("Please verify your address to proceed.");
          break;
        case 2: // invoice
          setError("Please create an invoice to proceed.");
          break;
      }
      return;
    }
    setError(null);
    if (currentStep < STEPS.length - 1) {
      setCurrentStep((prev) => prev + 1);
    } else {
      handleGoToDashboard();
    }
  }

  function handleGoToDashboard() {
    // Clear saved state on completion
    try {
      localStorage.removeItem(STORAGE_KEY);
    } catch (e) {
      console.error("Failed to clear wizard state:", e);
    }
    onComplete();
  }

  /**
   * Navigate to the previous step.
   *
   * All data entered on later steps is preserved in component state and in
   * localStorage so that the user can come back to those steps without losing
   * their progress. The wizard only clears state when the entire flow is
   * completed successfully.
   */
  function handleBack() {
    setError(null);
    if (currentStep > 0) {
      setCurrentStep((prev) => prev - 1);
    }
  }

  function renderStepContent() {
    switch (step.key) {
      case "wallet":
        return (
          <div className="wizard-step-content">
            <p>{step.description}</p>
            {walletAddress ? (
              <div className="wizard-wallet-connected">
                <span className="wizard-check">&#10003;</span>
                <span className="wizard-address">{walletAddress}</span>
              </div>
            ) : (
              <button className="wizard-btn wizard-btn--primary" onClick={handleConnectWallet}>
                Connect Freighter Wallet
              </button>
            )}
          </div>
        );
      case "verify":
        return (
          <div className="wizard-step-content">
            <p>{step.description}</p>
            <div className="wizard-field">
              <label className="wizard-label">Wallet Address</label>
              <input
                className="wizard-input"
                type="text"
                value={walletAddress}
                readOnly
              />
            </div>
            {verified ? (
              <div className="wizard-verified">
                <span className="wizard-check">&#10003;</span> Address verified
              </div>
            ) : (
              <button className="wizard-btn wizard-btn--primary" onClick={handleVerifyAddress}>
                Verify Address
              </button>
            )}
          </div>
        );
      case "invoice":
        return (
          <div className="wizard-step-content">
            <p>{step.description}</p>
            <div className="wizard-field">
              <label className="wizard-label">Amount (USDC)</label>
              <input
                className="wizard-input"
                type="number"
                min="0"
                step="0.01"
                placeholder="100.00"
                value={invoiceAmount}
                onChange={(e) => setInvoiceAmount(e.target.value)}
                disabled={invoiceCreated}
              />
            </div>
            <div className="wizard-field">
              <label className="wizard-label">Recipient</label>
              <input
                className="wizard-input"
                type="text"
                placeholder="customer@example.com or G..."
                value={invoiceRecipient}
                onChange={(e) => setInvoiceRecipient(e.target.value)}
                disabled={invoiceCreated}
              />
            </div>
            {invoiceCreated ? (
              <div className="wizard-verified">
                <span className="wizard-check">&#10003;</span> Invoice created
              </div>
            ) : (
              <button className="wizard-btn wizard-btn--primary" onClick={handleCreateInvoice}>
                Create Invoice
              </button>
            )}
          </div>
        );
      case "dashboard":
        return (
          <div className="wizard-step-content">
            <p>You&#39;re all set! Your merchant account is configured and your first invoice is ready.</p>
            <button className="wizard-btn wizard-btn--primary" onClick={handleGoToDashboard}>
              Go to Dashboard
            </button>
          </div>
        );
    }
  }

  return (
    <div className="wizard-overlay">
      <div className="wizard-container">
        <div className="wizard-header">
          <h2 className="wizard-title">Welcome to COMEBACKHERE</h2>
          <p className="wizard-subtitle">Complete these steps to start accepting payments</p>
        </div>

        <div className="wizard-progress">
          {STEPS.map((s, i) => (
            <div
              key={s.key}
              className={`wizard-progress-step${i === currentStep ? " wizard-progress-step--active" : ""}${i < currentStep ? " wizard-progress-step--done" : ""}`}
            >
              <div className="wizard-progress-circle">
                {i < currentStep ? "✓" : i + 1}
              </div>
              <span className="wizard-progress-label">{s.title}</span>
            </div>
          ))}
        </div>

        <div className="wizard-body">
          <h3 className="wizard-step-title">{step.title}</h3>
          {renderStepContent()}
          {error && <p className="wizard-error">{error}</p>}
        </div>

        <div className="wizard-footer">
          {/* Back button is shown on every step after the first */}
          {currentStep > 0 && (
            <button
              type="button"
              className="wizard-btn wizard-btn--secondary"
              onClick={handleBack}
              aria-label={`Go back to step ${currentStep} of ${STEPS.length}`}
            >
              Back
            </button>
          )}
          {currentStep < STEPS.length - 1 && (
            <button
              type="button"
              className="wizard-btn wizard-btn--primary"
              onClick={handleNext}
              disabled={!canProceedToNext()}
              aria-label={`Proceed to step ${currentStep + 2} of ${STEPS.length}`}
            >
              Next
            </button>
          )}
          {currentStep === STEPS.length - 1 && error && (
            <p className="wizard-progress-info">
              Step {currentStep + 1} of {STEPS.length}
            </p>
          )}
        </div>
      </div>
    </div>
  );
}
