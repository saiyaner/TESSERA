import { Component, createRef, type ErrorInfo, type ReactNode } from "react";

interface ErrorBoundaryProps {
  children: ReactNode;
}

interface ErrorBoundaryState {
  hasError: boolean;
  errorMessage: string;
}

/**
 * Top-level React error boundary (`AUDIT-P2-24`) so a render exception never
 * leaves the user on a blank SPA screen and always offers a recovery action.
 */
export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { hasError: false, errorMessage: "" };
  private readonly alertRef = createRef<HTMLDivElement>();

  static getDerivedStateFromError(error: unknown): ErrorBoundaryState {
    return {
      hasError: true,
      errorMessage: error instanceof Error ? error.message : "Unexpected render error",
    };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("TESSERA UI crashed inside React tree:", error, info.componentStack);
    // Move screen-reader/keyboard focus to the alert region so the recovery
    // message is announced immediately instead of leaving focus on a dead node.
    this.alertRef.current?.focus();
  }

  private handleReload = (): void => {
    window.location.reload();
  };

  private handleRecover = (): void => {
    this.setState({ hasError: false, errorMessage: "" });
    window.location.assign("/");
  };

  render(): ReactNode {
    if (!this.state.hasError) return this.props.children;
    return (
      <div
        ref={this.alertRef}
        role="alert"
        aria-labelledby="tessera-error-heading"
        aria-describedby="tessera-error-description"
        tabIndex={-1}
        className="flex min-h-screen items-center justify-center bg-[#111113] p-6 text-[#EDEDEC] focus:outline-none"
      >
        <div className="w-full max-w-lg rounded-[6px] border border-[#323238] bg-[#161619] p-6">
          <div className="font-telemetry text-label tracking-[0.06em] text-[#F87171] uppercase">
            TESSERA STUDIO RECOVERY
          </div>
          <h1
            id="tessera-error-heading"
            className="mt-2 text-heading font-semibold tracking-[-0.02em]"
          >
            Terjadi kesalahan tampilan
          </h1>
          <p id="tessera-error-description" className="mt-2 text-body text-[#9898A0]">
            Antarmuka menemui error tak terduga. Pekerjaan server Anda tetap aman; muat ulang
            halaman atau kembali ke beranda untuk melanjutkan.
          </p>
          {this.state.errorMessage ? (
            <div className="mt-3 break-words rounded-[4px] border border-[#242429] bg-[#111113] p-2.5 font-telemetry text-label text-[#F87171]">
              {this.state.errorMessage}
            </div>
          ) : null}
          <div className="mt-4 flex flex-wrap gap-2">
            <button
              type="button"
              onClick={this.handleReload}
              className="inline-flex items-center justify-center rounded-[4px] bg-[#F2542D] px-4 py-2 text-label font-semibold text-[#111113] transition-colors hover:bg-[#D9431F] focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D]"
            >
              Muat Ulang Halaman
            </button>
            <button
              type="button"
              onClick={this.handleRecover}
              className="inline-flex items-center justify-center rounded-[4px] border border-[#242429] px-4 py-2 text-label text-[#9898A0] transition-colors hover:bg-[#1E1E22] hover:text-[#EDEDEC] focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#F2542D]"
            >
              Kembali ke Beranda
            </button>
          </div>
        </div>
      </div>
    );
  }
}
