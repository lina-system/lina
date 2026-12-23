### Fixed

- Refuse to reopen an answered approval card with `403 not_owner_device` when the request does not come from an owner device. Any client with a valid token could withdraw an unused approval or open a rejected card again (lina#ISSUE)
