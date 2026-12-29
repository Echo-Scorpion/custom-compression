# Custom Compression

The library preserves content and helps a reader retrieve just what a task needs, from one record to an entire revision history.

## Language

### Content

**Original**

The exact bytes accepted for retention. Recreating a picture that looks the same does not establish equality with its **Original**.

**Revision**

A specific version of an item within a **Scope**. Two revisions can have identical **Originals** and different rights or retention dates.

**Scope**

The application-defined group within which sharing data is permitted. Membership alone grants no right to read a **Revision**.

**Representation**

A particular encoding of an **Original** or a **View** and the information needed to recover it.

**View**

An independently identified result prepared from one **Revision** for a particular use, such as a single page, image region or playback copy. A view has its own fidelity and permission requirements.
_Avoid_ Substitute original

**Chunk**

A contiguous portion of an **Original** that can be stored, verified and reused independently.

**Weighted range**

A nonempty interval in the coordinates of one **Original**, with an expected number of independent reads. It guides storage choices. It does not prove permission to read.

**Unobserved byte**

A byte outside every **Weighted range** supplied to the planner for that **Original**. A new request can contain only observed bytes if earlier ranges already covered it.

**Section**

A contiguous region of a block with its own reversible processing choice. All sections of the block share one encoding and integrity check. Only the complete block is independently recoverable.

**Dictionary**

Reusable compression data whose exact contents must be available to recover any **Representation** that depends on it.

### Reading and recovery

**Manifest**

The description of the pieces required to recover a specific **Revision** or **View**, including their order and identity.

**Compact file**

One directly seekable file containing the exact **Manifest** of a single **Revision**, any selected **Recipes**, their required stored blocks and the **Dictionaries** needed for recovery. It contains the entire **Original** in recoverable form. A reader still needs a trusted **Pin** and current authority.

**Source index**

A placement record for one **Manifest**. It names the verbatim **Chunk** occurrences whose stored blocks can be recovered directly from the same immutable **Original**. It carries no permissions.

**Verified range**

A requested part checked against independently trusted information for a particular **Representation**. It says nothing about unread data.

**Verified original**

An entire recovered **Original** checked against its expected length and identity from a trusted source.

**Delivery budget**

The time and resource limits for completing one kind of read at an agreed fidelity. A **View** cannot qualify for a request for a **Verified original**.

**Prepared body**

A fully encoded delivery of an approved output retained for reuse. The host charges its creation and verification once for the expected lifetime, then pays for each transfer. Keeping a prepared body does not confer permission to deliver it.

**Job pack**

A self-contained selection of **Revisions** and optional **Views** prepared for permitted offline work. Each entry retains its identity and intended use.

**Pin**

A trusted reference tying one **Revision** to the identity of its **Original** and its exact **Manifest**. A pin cannot grant permission.

**Referenced bytes**

The size of every stored piece a **Revision** refers to, counted once for each occurrence, plus its **Manifest** and one copy of each required **Dictionary**.

**Added bytes**

The size of the new stored objects created by a successful operation. This cost can be lower than the **Referenced bytes** when content is shared.

**Recipe**

The ordered instructions for producing one approved **View** from exact byte spans of a pinned **Revision** and independently retained pieces. A recipe binds the request, producer, fidelity and expected result.

**Session**

A temporary set of previously delivered bytes available to one principal for one pinned **Revision**. Cached data remains subject to a fresh access decision.

**Retention review**

A complete, scope-specific accounting of stored objects, host decisions and proposed removals. Its fingerprint identifies the inventory and decisions that were reviewed. Permission to act must come from the host.

**Orphan**

A stored block or dictionary with no reference from any existing manifest or recipe in the scope at review time. A manifest missing from the host catalog is an error, never an orphan.

**Hold**

An explicit instruction from the host to keep a revision or view and all its dependencies. A host must resolve a hold before it can authorize retirement.

**Transfer session**

An ordered exchange between one authorized sender and one recipient for one pinned **Revision**. The sender can refer to previously delivered bytes for a new approved **View** or to complete the **Verified original**. A transfer session is temporary and can be abandoned at any time.

**Transfer receipt**

The independent binding of an approved output identity to one exact message in a **Transfer session**. The host authenticates it and associates it with the correct request and recipient.

**Response update**

An optional, transient description of how to reconstruct the next complete result for the same authorized request from one exact earlier result. Each version has its own revision number and expected identity. Never use an update as the retained original.

**Revision series**

A short-lived writing context for successive complete versions of one item in the same **Scope**. It may reuse recent encodings while keeping each revision independently recoverable. It grants no access on its own.

**Standard body**

A complete, externally delimited result in one agreed standard coding. Its request, method, expected identity and authorization come from the host. A body can travel directly to a standard reader.

**Search index**

An optional **View** of the terms and locations in one separately approved text or caption view. The index, text and destination each have independent grants.

**Posting**

One term's presence on a page or during a caption interval. Repetitions within a location count once.
