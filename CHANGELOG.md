# Changelog

What changes for people using the generated SDKs (Go, Rust, TypeScript, Java,
Apex). All five share one version. Before 1.0, a breaking change bumps the minor
version.

Each version's section is copied into that release's notes on every SDK
repository by `scripts/release.sh`. Add an entry here for any breaking change,
in the same pull request. Names are given as they appear in the Box API; each
SDK spells them in its own convention (`deleter_user_ids` is `DeleterUserIds` in
Go).

## 0.15.0

### Breaking changes

- **A shared link's `permissions` is now a `FileSharedLinkPermissions`**, not a
  `SharedLinkPermissions`. The old type had mixed two unrelated Box types that
  share a name: the permissions on a file's shared link, and the enterprise
  settings for shared links.
  - `FileSharedLinkPermissions` has `can_download`, `can_preview`, and
    `can_edit`. All three are now required, as Box's specification says.
  - `SharedLinkPermissions` keeps only the enterprise settings:
    `shared_links_option`, `default_shared_link_type`,
    `notes_shared_link_option`, and `default_notes_shared_link_type`.

  **To upgrade:** where you name the type of a shared link's `permissions`,
  change it to `FileSharedLinkPermissions`, and drop the null or optional checks
  on its three fields. Code that reads enterprise configurations keeps the same
  type name. The JSON sent and received is unchanged.

## 0.14.0

### Breaking changes

- **The search option `deleted_user_ids` is now `deleter_user_ids`**, following
  Box's correction to its API specification.

  **To upgrade:** rename the option. Check any search that used the old name:
  Box may have ignored that filter.
- **A shared link's `access` is now required** instead of optional, because
  Box's specification now lists it as always present.

  **To upgrade:** drop the null or optional check when reading it, and set it
  if you build a shared link value yourself.

### Added

- AI Sessions (API version 2026.0): list sessions and delete a session.
