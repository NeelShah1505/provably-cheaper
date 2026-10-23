"use client";

import React from "react";

export type ModelModalityType =
  | "chat"
  | "reasoning"
  | "embedding"
  | "image"
  | "video"
  | "audio_stt"
  | "audio_tts"
  | "realtime"
  | "moderation"
  | "fine_tune"
  | "completion";

export interface ModalityMeta {
  type: ModelModalityType;
  label: string;
  description: string;
  badgeClass: string;
  borderClass: string;
  textClass: string;
}

export function detectModelModality(
  modelId: string,
  supportsChat?: boolean,
): ModelModalityType {
  const id = modelId.toLowerCase();

  if (id.includes("embed") || id.includes("bge-")) return "embedding";
  if (id.includes("moderation")) return "moderation";
  if (id.includes("sora") || id.includes("veo") || (id.includes("video") && !id.includes("vision"))) {
    return "video";
  }
  if (
    id.includes("dall-e") ||
    id.includes("image") ||
    id.includes("imagen") ||
    id.includes("flux")
  ) {
    return "image";
  }
  if (id.includes("whisper") || id.includes("transcribe")) return "audio_stt";
  if (id.includes("tts") || id.includes("speech") || id.includes("lyria")) return "audio_tts";
  if (id.includes("realtime") || id.includes("audio-preview") || id.includes("gpt-audio")) {
    return "realtime";
  }
  if (id.startsWith("ft:") || id.includes("/ft:") || id.includes("ft-")) return "fine_tune";
  if (id.includes("babbage") || id.includes("davinci") || (id.includes("instruct") && supportsChat === false)) {
    return "completion";
  }
  if (
    id.includes("o1") ||
    id.includes("o3") ||
    id.includes("o4") ||
    id.includes("reasoner") ||
    id.includes("r1") ||
    id.includes("deep-research") ||
    id.includes("thinking")
  ) {
    return "reasoning";
  }

  return "chat";
}

export const MODALITY_CONFIG: Record<ModelModalityType, ModalityMeta> = {
  chat: {
    type: "chat",
    label: "Chat LLM",
    description: "Conversational chat completion model",
    badgeClass: "bg-[#EBF5EE] text-[#2D6A4F] border-[#2D6A4F]/25",
    borderClass: "border-[#2D6A4F]/30",
    textClass: "text-[#2D6A4F]",
  },
  reasoning: {
    type: "reasoning",
    label: "Reasoning",
    description: "Chain-of-thought deep reasoning model",
    badgeClass: "bg-[#FFF3E0] text-[#D97706] border-[#D97706]/25",
    borderClass: "border-[#D97706]/30",
    textClass: "text-[#D97706]",
  },
  embedding: {
    type: "embedding",
    label: "Embedding",
    description: "Dense vector text embedding model",
    badgeClass: "bg-[#E0F2FE] text-[#0369A1] border-[#0369A1]/25",
    borderClass: "border-[#0369A1]/30",
    textClass: "text-[#0369A1]",
  },
  image: {
    type: "image",
    label: "Image Gen",
    description: "Visual image generation & synthesis model",
    badgeClass: "bg-[#F3E8FF] text-[#7E22CE] border-[#7E22CE]/25",
    borderClass: "border-[#7E22CE]/30",
    textClass: "text-[#7E22CE]",
  },
  video: {
    type: "video",
    label: "Video Gen",
    description: "Generative video synthesis model",
    badgeClass: "bg-[#FFEDD5] text-[#C2410C] border-[#C2410C]/25",
    borderClass: "border-[#C2410C]/30",
    textClass: "text-[#C2410C]",
  },
  audio_stt: {
    type: "audio_stt",
    label: "Audio STT",
    description: "Speech-to-text audio transcription model",
    badgeClass: "bg-[#EFF6FF] text-[#1D4ED8] border-[#1D4ED8]/25",
    borderClass: "border-[#1D4ED8]/30",
    textClass: "text-[#1D4ED8]",
  },
  audio_tts: {
    type: "audio_tts",
    label: "Audio TTS",
    description: "Text-to-speech voice synthesis model",
    badgeClass: "bg-[#EEF2FF] text-[#4338CA] border-[#4338CA]/25",
    borderClass: "border-[#4338CA]/30",
    textClass: "text-[#4338CA]",
  },
  realtime: {
    type: "realtime",
    label: "Realtime",
    description: "Ultra-low latency conversational audio model",
    badgeClass: "bg-[#ECFDF5] text-[#047857] border-[#047857]/25",
    borderClass: "border-[#047857]/30",
    textClass: "text-[#047857]",
  },
  fine_tune: {
    type: "fine_tune",
    label: "Fine-Tuned",
    description: "Custom fine-tuned specialized model",
    badgeClass: "bg-[#FFE4E6] text-[#BE123C] border-[#BE123C]/25",
    borderClass: "border-[#BE123C]/30",
    textClass: "text-[#BE123C]",
  },
  moderation: {
    type: "moderation",
    label: "Moderation",
    description: "Content safety and policy moderation filter",
    badgeClass: "bg-[#F1F5F9] text-[#475569] border-[#475569]/25",
    borderClass: "border-[#475569]/30",
    textClass: "text-[#475569]",
  },
  completion: {
    type: "completion",
    label: "Completion",
    description: "Legacy text completion engine",
    badgeClass: "bg-[#F5F5F4] text-[#57534E] border-[#57534E]/25",
    borderClass: "border-[#57534E]/30",
    textClass: "text-[#57534E]",
  },
};

export function ModalityIcon({ type, className = "w-3 h-3" }: { type: ModelModalityType; className?: string }) {
  switch (type) {
    case "chat":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M8 12h.01M12 12h.01M16 12h.01M21 12c0 4.418-4.03 8-9 8a9.863 9.863 0 01-4.255-.949L3 20l1.395-3.72C3.512 15.042 3 13.574 3 12c0-4.418 4.03-8 9-8s9 3.582 9 8z" />
        </svg>
      );
    case "reasoning":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M13 10V3L4 14h7v7l9-11h-7z" />
        </svg>
      );
    case "embedding":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M19 11H5m14 0a2 2 0 012 2v6a2 2 0 01-2 2H5a2 2 0 01-2-2v-6a2 2 0 012-2m14 0V9a2 2 0 00-2-2M5 11V9a2 2 0 012-2m0 0V5a2 2 0 012-2h6a2 2 0 012 2v2M7 7h10" />
        </svg>
      );
    case "image":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M4 16l4.586-4.586a2 2 0 012.828 0L16 16m-2-2l1.586-1.586a2 2 0 012.828 0L20 14m-6-6h.01M6 20h12a2 2 0 002-2V6a2 2 0 00-2-2H6a2 2 0 00-2 2v12a2 2 0 002 2z" />
        </svg>
      );
    case "video":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z" />
        </svg>
      );
    case "audio_stt":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M19 11a7 7 0 01-7 7m0 0a7 7 0 01-7-7m7 7v4m0 0H8m4 0h4m-4-8a3 3 0 01-3-3V5a3 3 0 116 0v6a3 3 0 01-3 3z" />
        </svg>
      );
    case "audio_tts":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M15.536 8.464a5 5 0 010 7.072m2.828-9.9a9 9 0 010 12.728M5.586 15H4a1 1 0 01-1-1v-4a1 1 0 011-1h1.586l4.707-4.707C10.923 3.663 12 4.109 12 5v14c0 .891-1.077 1.337-1.707.707L5.586 15z" />
        </svg>
      );
    case "realtime":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M5.636 18.364a9 9 0 010-12.728m12.728 0a9 9 0 010 12.728m-9.9-2.828a5 5 0 010-7.072m7.072 0a5 5 0 010 7.072M13 12a1 1 0 11-2 0 1 1 0 012 0z" />
        </svg>
      );
    case "fine_tune":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M12 6V4m0 2a2 2 0 100 4m0-4a2 2 0 110 4m-6 8a2 2 0 100-4m0 4a2 2 0 110-4m0 4v2m0-6V4m6 6v10m6-2a2 2 0 100-4m0 4a2 2 0 110-4m0 4v2m0-6V4" />
        </svg>
      );
    case "moderation":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z" />
        </svg>
      );
    case "completion":
      return (
        <svg className={className} fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
          <path strokeLinecap="round" strokeLinejoin="round" d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z" />
        </svg>
      );
  }
}

interface ModelModalityBadgeProps {
  modelId: string;
  supportsChat?: boolean;
  supportsVision?: boolean;
  supportsTools?: boolean;
  compact?: boolean;
  showCapabilities?: boolean;
}

export function ModelModalityBadge({
  modelId,
  supportsChat,
  supportsVision,
  supportsTools,
  compact = false,
  showCapabilities = true,
}: ModelModalityBadgeProps) {
  const modalityType = detectModelModality(modelId, supportsChat);
  const meta = MODALITY_CONFIG[modalityType];

  return (
    <div className="inline-flex items-center gap-1.5 flex-wrap">
      {/* Primary Modality Badge */}
      <span
        title={meta.description}
        className={`inline-flex items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-bold font-mono transition-colors ${meta.badgeClass}`}
      >
        <ModalityIcon type={modalityType} className="w-3 h-3 shrink-0" />
        <span>{compact ? meta.label.replace(" Generation", "").replace(" Gen", "").replace(" Audio", "") : meta.label}</span>
      </span>

      {/* Auxiliary Capabilities: Tools & Vision */}
      {showCapabilities && (
        <>
          {supportsTools && modalityType !== "embedding" && modalityType !== "moderation" && (
            <span
              title="Supports Function Calling & Agentic Tool Execution"
              className="inline-flex items-center gap-1 rounded-md border border-[var(--color-line)] bg-[var(--color-surface2)] px-1.5 py-0.5 text-[10px] font-mono text-[var(--color-muted-light)]"
            >
              <svg className="w-3 h-3 text-[var(--color-muted)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                <path strokeLinecap="round" strokeLinejoin="round" d="M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z" />
              </svg>
              Tools
            </span>
          )}

          {supportsVision && (
            <span
              title="Supports Visual Image Understanding & Multimodal Inputs"
              className="inline-flex items-center gap-1 rounded-md border border-[var(--color-line)] bg-[var(--color-surface2)] px-1.5 py-0.5 text-[10px] font-mono text-[var(--color-muted-light)]"
            >
              <svg className="w-3 h-3 text-[var(--color-muted)]" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth="2">
                <path strokeLinecap="round" strokeLinejoin="round" d="M15 12a3 3 0 11-6 0 3 3 0 016 0z" />
                <path strokeLinecap="round" strokeLinejoin="round" d="M2.458 12C3.732 7.943 7.523 5 12 5c4.478 0 8.268 2.943 9.542 7-1.274 4.057-5.064 7-9.542 7-4.477 0-8.268-2.943-9.542-7z" />
              </svg>
              Vision
            </span>
          )}
        </>
      )}
    </div>
  );
}
