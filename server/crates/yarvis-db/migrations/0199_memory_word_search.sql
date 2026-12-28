-- Lets recall find a memory by the words in it. The 'simple' configuration
-- keeps words as written, so names aren't stemmed. Postgres reads "Sam/Priya"
-- or a link's path as one word, so slashes become spaces. It skips what it
-- takes for an HTML tag, such as a link in angle brackets, so "<" does too. It
-- also refuses a tsvector over 1MB, which would fail this migration or a later
-- save, so only the start of a very long memory is indexed. Recall's query
-- uses the same expression (MemoryStore::word_matches).
CREATE INDEX memories_words_idx ON memories USING gin (to_tsvector('simple', translate(left(content, 100000), '/<', '  ')));
