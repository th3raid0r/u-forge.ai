-- HQ belongs to the corresponding Standard vector, not just a row ID.
-- Replacing Standard clears both HQ columns on the binding and the vector
-- in the same transaction. Retry and retirement delete both lanes together.
ALTER TABLE semantic_editions ADD COLUMN hq_space TEXT;
ALTER TABLE semantic_editions ADD COLUMN hq_generation TEXT;
ALTER TABLE passage_vectors ADD COLUMN hq_embedding BLOB;
