Permission checks for context and service decisions now go through one pure model.

`UserContext::can` and `PermissionService::user_has_permission` ask the same
function (`permission_model`): a principal holds what its roles grant, narrowed
by its token's scope, and only an administrator and the background principal
bypass the role table. Property tests prove the result never exceeds the roles
intersected with the token scope, and a route walk checks that an anonymous
client is refused on the write routes it finds in the kernel's route sources
(public endpoints excluded) unless the site granted the permission. A token
narrower than `full` can no longer reach a plugin route that declares no
permission with a write method, a plugin grant on a comment no longer opens
past such a token, and a full scope token reads its roles fresh like every other
token. A few inline "administrator or has the permission" checks became `can`.
No permission names change and no migration.
