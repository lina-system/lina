-- Existing decisions have no known return address. Never infer one from the current app session.
ALTER TABLE public.intake_decisions
    ADD COLUMN source_conversation uuid,
    ADD COLUMN answer_to uuid REFERENCES public.intake_decisions (decision_id),
    ADD FOREIGN KEY (source_conversation, sender) REFERENCES talk.conversations (conversation_id, agent_id),
    ADD CHECK (source_conversation IS NULL OR source = 'agent'),
    ADD CHECK (answer_to IS NULL OR source_conversation IS NOT NULL);

CREATE UNIQUE INDEX intake_one_answer ON public.intake_decisions (answer_to)
    WHERE route = 'pass' AND answer_to IS NOT NULL;
