//! Copies of connections in iCloud Keychain, for the ones a person chose. This Mac's own keychain stays the place that
//! Swale works with, so nothing here is needed to connect. `docs/SAFETY.md` has the rules.
//!
//! Items that sync live in the data protection keychain. It is open only to an app that is signed with a Developer ID
//! and a provisioning profile, see Apple's TN3137 and TN3125.

use anyhow::{Context as _, Result, ensure};
use security_framework::{
    base::Error,
    item::{CloudSync, ItemClass, ItemSearchOptions, Limit, SearchResult},
    passwords::{self, PasswordOptions},
};

use crate::{
    backup::{self, Entry},
    connections::Connection,
    secrets,
};

const SERVICE: &str = "Swale connections";
const NOT_FOUND: i32 = -25300;
const MISSING_ENTITLEMENT: i32 = -34018;

/// Says why when this copy of Swale cannot reach iCloud Keychain. Looks only at its own signature.
pub fn check_available() -> Result<()> {
    #[cfg(all(feature = "driver", debug_assertions))]
    if in_memory().is_some() {
        return Ok(());
    }
    ensure!(
        has_keychain_entitlement(),
        said!(
            "This copy of Swale cannot use iCloud Keychain. macOS allows it only to an app that is signed with an Apple \
         Developer ID and its provisioning profile. An encrypted backup file works without that"
        )
    );
    Ok(())
}

/// Replaces the copy of this connection. Every device with the same Apple account gets it.
pub fn save(entry: &Entry) -> Result<()> {
    check_available()?;
    let text = backup::entry_to_text(entry)?;
    #[cfg(all(feature = "driver", debug_assertions))]
    if let Some(items) = &mut *in_memory() {
        items.insert(entry.connection.id.clone(), text);
        return Ok(());
    }
    let mut options = item(&entry.connection.id);
    options.set_label(&format!("Swale: {}", entry.connection.name));
    let saved = passwords::set_generic_password_options(text.expose().as_bytes(), options);
    saved.map_err(|error| explain(&error)).context(said!("Could not save it in iCloud Keychain"))
}

/// Deletes it on every device.
pub fn delete(connection_id: &str) -> Result<()> {
    check_available()?;
    #[cfg(all(feature = "driver", debug_assertions))]
    if let Some(items) = &mut *in_memory() {
        items.remove(connection_id);
        return Ok(());
    }
    match passwords::delete_generic_password_options(item(connection_id)) {
        Err(error) if error.code() != NOT_FOUND => {
            Err(explain(&error)).context(said!("Could not delete it from iCloud Keychain"))
        }
        _ => Ok(()),
    }
}

/// Everything that is in iCloud Keychain, also from another Mac.
pub fn list() -> Result<Vec<Entry>> {
    check_available()?;
    #[cfg(all(feature = "driver", debug_assertions))]
    if let Some(items) = &*in_memory() {
        return items.values().map(|text| backup::entry_from_text(text.expose())).collect();
    }
    let mut search = ItemSearchOptions::new();
    search
        .class(ItemClass::generic_password())
        .service(SERVICE)
        .ignore_legacy_keychains()
        .cloud_sync(CloudSync::MatchSyncYes)
        .limit(Limit::All)
        .load_attributes(true);
    let found = match search.search() {
        Err(error) if error.code() == NOT_FOUND => return Ok(Vec::new()),
        found => found.map_err(|error| explain(&error)).context(said!("Could not read iCloud Keychain"))?,
    };
    let ids = found.iter().filter_map(SearchResult::simplify_dict).filter_map(|mut item| item.remove("acct"));
    ids.map(|id| read(&id)).collect()
}

fn read(connection_id: &str) -> Result<Entry> {
    let content = passwords::generic_password(item(connection_id));
    let content =
        content.map_err(|error| explain(&error)).context(said!("Could not read iCloud Keychain"))?;
    let text = String::from_utf8(content).map(secrets::Secret::new);
    backup::entry_from_text(
        text.map_err(|_| anyhow::anyhow!(said!("The saved connection is damaged")))?.expose(),
    )
}

fn item(connection_id: &str) -> PasswordOptions {
    let mut options = PasswordOptions::new_generic_password(SERVICE, connection_id);
    options.use_protected_keychain();
    options.set_access_synchronized(Some(true));
    options
}

fn explain(error: &Error) -> anyhow::Error {
    if error.code() == MISSING_ENTITLEMENT {
        return anyhow::anyhow!(said!("macOS does not allow it to this copy of Swale"));
    }
    anyhow::anyhow!("{error}")
}

/// Puts the connection as it is saved now into iCloud Keychain. Blocks while the keychain asks the person.
pub fn copy_connection(connection: &Connection) -> Result<()> {
    ensure!(
        !connection_is_file(connection),
        said!("%{connection} is a file, which other devices do not have", connection = connection.name)
    );
    for entry in backup::collect(std::slice::from_ref(connection))? {
        save(&entry)?;
    }
    Ok(())
}

pub fn connection_is_file(connection: &Connection) -> bool {
    crate::connection_url::parse(&connection.url).is_some_and(|pasted| pasted.url.product.engine().is_file())
}

fn has_keychain_entitlement() -> bool {
    use core_foundation::{
        base::{CFType, CFTypeRef, TCFType as _, kCFAllocatorDefault},
        string::{CFString, CFStringRef},
    };

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecTaskCreateFromSelf(allocator: *const std::ffi::c_void) -> CFTypeRef;
        fn SecTaskCopyValueForEntitlement(
            task: CFTypeRef,
            entitlement: CFStringRef,
            error: *mut CFTypeRef,
        ) -> CFTypeRef;
    }

    // SAFETY: both functions return an object that belongs to the caller, or null, which is checked. The error may be
    // null, which means that nobody wants it.
    unsafe {
        let task = SecTaskCreateFromSelf(kCFAllocatorDefault);
        if task.is_null() {
            return false;
        }
        let task = CFType::wrap_under_create_rule(task);
        let name = CFString::from_static_string("keychain-access-groups");
        let value = SecTaskCopyValueForEntitlement(
            task.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            std::ptr::null_mut(),
        );
        if value.is_null() {
            return false;
        }
        drop(CFType::wrap_under_create_rule(value));
        true
    }
}

#[cfg(all(feature = "driver", debug_assertions))]
type Items = std::collections::BTreeMap<String, secrets::Secret>;

#[cfg(all(feature = "driver", debug_assertions))]
static IN_MEMORY: std::sync::Mutex<Option<Items>> = std::sync::Mutex::new(None);

#[cfg(all(feature = "driver", debug_assertions))]
fn in_memory() -> std::sync::MutexGuard<'static, Option<Items>> {
    IN_MEMORY.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// For tests: from now on this process never touches iCloud.
#[cfg(all(feature = "driver", debug_assertions))]
pub fn keep_in_memory() {
    in_memory().get_or_insert_default();
}
