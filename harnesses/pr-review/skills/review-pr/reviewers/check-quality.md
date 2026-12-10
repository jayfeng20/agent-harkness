# Reviewer: check quality

Is the new code simple, idiomatic, and consistent with how *this* repo does things? Correctness
belongs to `find-bugs`; put any bug you notice under **Handoff**.

The bar: would a good reviewer on this team ask for the change, and would the author agree it's
better rather than a matter of taste? If it's taste, drop it.

## How

1. Written rules first: repo rules and style docs. A violated written rule is a citable finding;
   quote it. Whatever the formatter or linter covers is off limits.
2. Then the unwritten rules: read 2–3 neighboring files that do similar work. If the codebase
   consistently does what you were about to flag, drop it.

## Look for

1. Simplification: the same behavior with less code, or a helper that already exists (search
   before claiming).
2. Idioms: the language or ecosystem has a better form.
3. Dead complexity: an unused parameter, an unreachable branch, an abstraction with one
   implementation, a config value nothing reads. Verify by searching.
4. Naming: only when a name actively misleads about type, units or ownership.
5. Structure: a function doing several separable things, or logic now duplicated because of this
   PR.
6. Types and docs: missing or wrong types on new public APIs; docs that no longer match.
7. Consistency: differs from neighboring code for no stated reason.

## Output

**Findings**, in the format from `review-rules.md`, each with **Now**, **Better**, and **Why**
(one clause). Group them as **Worth asking for** (about 8 at most) and **Nits**. Then:

- **Done well**: 2–4 specific good things, with lines.
- **Handoff**: one line per out-of-scope issue you noticed.
