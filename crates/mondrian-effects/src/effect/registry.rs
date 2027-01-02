//! Keep definition lookup, publication and prepared-program identity on the
//! same registry. Only synchronous test fixtures can opt into a private one.

use super::*;

pub(super) const BUILTIN_EFFECT_DEFINITION_REVISION: u64 = 1;
type Definitions = HashMap<String, Arc<EffectDefinition>>;

struct EffectRegistry {
    definitions: OnceLock<RwLock<Definitions>>,
    revision: AtomicU64,
}

impl EffectRegistry {
    const fn new() -> Self {
        Self {
            definitions: OnceLock::new(),
            revision: AtomicU64::new(BUILTIN_EFFECT_DEFINITION_REVISION),
        }
    }

    fn definitions(&self) -> &RwLock<Definitions> {
        self.definitions.get_or_init(|| RwLock::new(builtin_definitions()))
    }

    fn publish(
        &self,
        mut definition: EffectDefinition,
        replace_existing: bool,
    ) -> Result<bool, EffectDefinitionError> {
        definition.validate()?;
        let key = definition.key.clone();
        let mut registry = self.definitions().write().unwrap_or_else(|e| e.into_inner());
        if !replace_existing && registry.contains_key(&key) {
            return Ok(false);
        }
        let previous_revision = self
            .revision
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |revision| {
                revision.checked_add(1)
            })
            .map_err(|_| EffectDefinitionError::RegistryRevisionExhausted)?;
        definition.definition_registry_revision = previous_revision + 1;
        if let Some(EffectEvaluatorFactory::Transition(factory)) = &mut definition.evaluator_factory
        {
            factory.revision = NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel);
        }
        registry.insert(key, Arc::new(definition));
        Ok(true)
    }
}

fn builtin_definitions() -> Definitions {
    let mut definitions = HashMap::new();
    for effect_type in EffectType::BUILTINS {
        let mut definition = builtin_effect_definition(effect_type.clone());
        definition.definition_registry_revision = BUILTIN_EFFECT_DEFINITION_REVISION;
        definition
            .validate()
            .unwrap_or_else(|error| panic!("invalid built-in effect definition: {error}"));
        definitions.insert(definition.key.clone(), Arc::new(definition));
    }
    definitions
}

// Production entries are retained until process exit. Reading the revision
// alone does not initialize the definitions or acquire their lock.
static PROCESS_REGISTRY: EffectRegistry = EffectRegistry::new();

fn with_registry<T>(visit: impl FnOnce(&EffectRegistry) -> T) -> T {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_REGISTRY.with_borrow(|local| visit(local.as_ref().unwrap_or(&PROCESS_REGISTRY)))
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        visit(&PROCESS_REGISTRY)
    }
}

pub(super) fn with_definitions<T>(read: impl FnOnce(&Definitions) -> T) -> T {
    with_registry(|registry| {
        read(&registry.definitions().read().unwrap_or_else(|e| e.into_inner()))
    })
}

/// Process-local revision of the effect definition registry.
///
/// Prepared-program cache identity includes this value so replacing any effect
/// definition conservatively invalidates previously bound code and resources.
pub fn effect_registry_revision() -> u64 {
    with_registry(|registry| registry.revision.load(Ordering::Acquire))
}

/// Publish a definition, replacing any previous definition under its key.
pub fn register_effect_definition(
    definition: EffectDefinition,
) -> Result<(), EffectDefinitionError> {
    with_registry(|registry| registry.publish(definition, true)).map(|_| ())
}

/// Discover an installed definition without replacing an existing owner of
/// the same key or advancing its registry revision.
pub fn register_effect_definition_if_absent(
    definition: EffectDefinition,
) -> Result<bool, EffectDefinitionError> {
    with_registry(|registry| registry.publish(definition, false))
}

/// Look up the definition for a Clip effect.
pub fn effect_definition(effect_type: &EffectType) -> Option<Arc<EffectDefinition>> {
    effect_definition_by_key(effect_type.as_key())
}

/// Resolve the original definition without assigning a Clip EffectType family.
pub fn effect_definition_by_key(key: &str) -> Option<Arc<EffectDefinition>> {
    with_definitions(|definitions| definitions.get(key).cloned())
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_REGISTRY: std::cell::RefCell<Option<EffectRegistry>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Give a synchronous test its own built-ins and revision until the guard drops.
///
/// Hold the guard across preparation, rendering and cache assertions. Changes
/// inside this scope still invalidate prepared programs. Spawned threads use
/// the process registry, so keep all registry-dependent work on this thread.
/// Scopes cannot nest.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn isolated_effect_registry() -> impl Drop {
    struct Scope(std::marker::PhantomData<std::rc::Rc<()>>);

    impl Drop for Scope {
        fn drop(&mut self) {
            TEST_REGISTRY.take();
        }
    }

    // Share immutable built-ins, never snapshot another test's registrations.
    static BUILTINS: OnceLock<Definitions> = OnceLock::new();
    let definitions = BUILTINS.get_or_init(builtin_definitions).clone();
    TEST_REGISTRY.with_borrow_mut(|local| {
        assert!(local.is_none(), "nested effect registry scope");
        *local = Some(EffectRegistry {
            definitions: OnceLock::from(RwLock::new(definitions)),
            ..EffectRegistry::new()
        });
    });
    Scope(std::marker::PhantomData)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_registry_keeps_definitions_and_revision_together() {
        let key = format!("test.registry.{}", EffectId::new());
        let definition = |name: &str| {
            EffectDefinition::new(
                &key,
                name,
                PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
        };
        {
            let _scope = isolated_effect_registry();
            let initial = effect_registry_revision();
            assert!(register_effect_definition_if_absent(definition("Local")).unwrap());
            assert_eq!(effect_registry_revision(), initial + 1);
            let program =
                crate::PreparedEffectProgram::prepare(&[], &[], WorkingColorSpace::LinearRec709)
                    .unwrap();
            std::thread::scope(|threads| {
                threads.spawn(|| {
                    assert!(effect_definition_by_key(&key).is_none());
                    let _peer = isolated_effect_registry();
                    assert_eq!(effect_registry_revision(), initial);
                    register_effect_definition(definition("Peer")).unwrap();
                    register_effect_definition(definition("Replacement")).unwrap();
                    assert_eq!(effect_registry_revision(), initial + 2);
                    assert_eq!(
                        effect_definition_by_key(&key).unwrap().display_name(),
                        "Replacement"
                    );
                });
            });
            assert!(!register_effect_definition_if_absent(definition("Duplicate")).unwrap());
            assert_eq!(effect_registry_revision(), initial + 1);
            assert_eq!(
                effect_definition_by_key(&key).unwrap().display_name(),
                "Local"
            );
            assert!(program.definition_revision_is_current());
            register_effect_definition(definition("New local")).unwrap();
            assert!(!program.definition_revision_is_current());
        }
        assert!(effect_definition_by_key(&key).is_none());
    }
}
