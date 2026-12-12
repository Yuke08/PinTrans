import React from "react";

export type BrandKey =
  | "paddle"
  | "wechat"
  | "edge"
  | "deepseek"
  | "openai"
  | "gemini"
  | "qwen"
  | "ollama"
  | "deepl";

export const BrandMark: React.FC<{ brand: BrandKey; size?: number }> = ({
  brand,
  size = 17,
}) => {
  switch (brand) {
    case "paddle":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none">
          <rect x="3" y="3" width="8" height="8" rx="2" fill="#2932E1" />
          <rect x="13" y="3" width="8" height="8" rx="2" fill="#4CC2FF" />
          <rect x="3" y="13" width="8" height="8" rx="2" fill="#4CC2FF" opacity="0.75" />
          <rect x="13" y="13" width="8" height="8" rx="2" fill="#2932E1" opacity="0.85" />
        </svg>
      );
    case "wechat":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none">
          <ellipse cx="9.5" cy="10" rx="6.5" ry="5.5" fill="#07C160" />
          <ellipse
            cx="15.5"
            cy="14.5"
            rx="5.5"
            ry="4.5"
            fill="#2DD47B"
            stroke="var(--bg-card)"
            strokeWidth="1.4"
          />
        </svg>
      );
    case "edge":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none">
          <circle cx="12" cy="12" r="9" fill="#0078D4" opacity="0.2" />
          <path
            d="M5 13c0-4.4 3.6-8 8-8 3.6 0 6.5 2.4 7 5.5-1.4-1.3-3.5-1.8-5.5-1.2-2.6.8-4.2 3.3-3.5 6 .5 1.8 1.9 3.1 3.7 3.5-1.1.5-2.3.7-3.6.7-3.4 0-6.1-2.8-6.1-6.5z"
            fill="#38BDF8"
          />
        </svg>
      );
    case "deepseek":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none">
          <path
            d="M4 13.5C4 8.8 7.8 5 12.5 5c4.2 0 7.5 3.1 7.5 7.2 0 3.7-2.8 6.8-6.8 6.8-2.3 0-4.3-.9-5.6-2.4-.5.6-1.5 1-2.6 1 .7-1.1 1-2.2-1-4.1z"
            fill="#4D6BFE"
          />
          <circle cx="14.5" cy="10.5" r="1.4" fill="white" />
        </svg>
      );
    case "openai":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="#10A37F" strokeWidth="1.9">
          <polygon points="12 2.5 20 7.2 20 16.8 12 21.5 4 16.8 4 7.2" />
          <circle cx="12" cy="12" r="3" />
        </svg>
      );
    case "gemini":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none">
          <path
            d="M12 2C12.8 7.8 16.2 11.2 22 12c-5.8.8-9.2 4.2-10 10-.8-5.8-4.2-9.2-10-10 5.8-.8 9.2-4.2 10-10z"
            fill="#60A5FA"
          />
        </svg>
      );
    case "qwen":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="#7C3AED" strokeWidth="2">
          <polygon points="12 3 20 8 20 16 12 21 4 16 4 8" />
          <path d="M12 12l5 5" />
        </svg>
      );
    case "ollama":
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
        >
          <path d="M8 9V5a1.5 1.5 0 0 1 3 0v3M13 8V5a1.5 1.5 0 0 1 3 0v4" />
          <rect x="6" y="9" width="12" height="11" rx="5" />
          <circle cx="10" cy="14" r="1" fill="currentColor" />
          <circle cx="14" cy="14" r="1" fill="currentColor" />
        </svg>
      );
    case "deepl":
      return (
        <svg width={size} height={size} viewBox="0 0 24 24" fill="none">
          <path
            d="M12 3L4 8v8l8 5 8-5V8l-8-5z"
            fill="#0F2B46"
            stroke="#38BDF8"
            strokeWidth="1.5"
          />
          <path
            d="M9 10l6 4-6 2"
            stroke="#60CDFF"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      );
  }
};
