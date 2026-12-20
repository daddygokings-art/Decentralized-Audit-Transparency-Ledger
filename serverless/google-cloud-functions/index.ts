/**
 * Google Cloud Functions Event Processor (#522)
 *
 * Handles HTTP and Cloud Pub/Sub triggers for contract events.
 */

import { HttpFunction, EventFunction } from "@google-cloud/functions-framework";
import { ServerlessEventPipeline } from "../core/pipeline";
import { ContractEvent } from "../core/types";
import { parseContractEvent } from "./parseContractEvent";

const pipeline = new ServerlessEventPipeline(
  { targetFormat: "json" },
  [],
  [{ destination: "gcp-pubsub", topicOrQueueArn: "projects/audit-ledger/topics/processed-events" }]
);

// HTTP Cloud Function
export const processContractEventHttp: HttpFunction = async (req, res) => {
  if (req.method !== "POST") {
    res.status(405).send("Method Not Allowed");
    return;
  }

  const event: ContractEvent = req.body;
  const result = await pipeline.processEvent(event);
  res.status(result.success ? 200 : 500).json(result);
};

// PubSub Cloud Function Trigger
export const processContractEventPubSub: EventFunction = async (cloudEvent: any) => {
  const base64Data = cloudEvent.data?.message?.data;
  if (!base64Data) return;

  const jsonStr = Buffer.from(base64Data, "base64").toString();
  const parsed = parseContractEvent(jsonStr);
  if (!parsed.ok) {
    // Acknowledge (return) rather than throw so Pub/Sub does not redeliver a poison message forever.
    console.error(
      `Dropping invalid Pub/Sub message ${cloudEvent.data?.message?.messageId ?? "unknown"}: ${parsed.error}`
    );
    return;
  }
  const event: ContractEvent = parsed.event;

  await pipeline.processEvent(event);
};
