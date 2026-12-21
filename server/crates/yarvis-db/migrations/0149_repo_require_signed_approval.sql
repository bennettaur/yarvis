-- Whether approving a factory PR on this repo needs a hardware security key's
-- signature.
ALTER TABLE repos ADD COLUMN require_signed_approval boolean DEFAULT false NOT NULL;
