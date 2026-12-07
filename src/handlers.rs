use crate::{
    delivery::{Queue, StoredReply},
    AsyncRequest,
};
use serde_json::{json, Value};
use sqlx::{types::Json, PgPool, Row};
use std::collections::HashMap;

pub(crate) const WEAPON_JSON: &str = "jsonb_build_object(
    'weapon', weapon, 'owner', owner, 'attributes', attributes,
    'baseDamage', base_damage, 'bonusDamage', bonus_damage,
    'bonusAttributes', bonus_attributes, 'stateAttributes', state_attributes,
    'embedding', NULL::text, 'createdAt', created_at,
    'updatedAt', updated_at, 'version', version
)";

pub(crate) const PEOPLE_JSON: &str = "jsonb_build_object(
    'codeFirstName', code_first_name, 'codeLastName', code_last_name, 'title', title, 'name', name,
    'firstName', first_name, 'lastName', last_name,
    'physicPower', physic_power, 'magicPower', magic_power, 'utilityPower', utility_power,
    'dob', dob, 'race', race, 'attributes', attributes, 'gender', gender,
    'assSize', ass_size, 'boobsSize', boobs_size, 'heightCm', height_cm, 'weightKg', weight_kg,
    'profession', profession, 'combat', combat, 'favoriteFoods', favorite_foods, 'job', job,
    'physics', physics, 'knownAs', known_as, 'personality', personality, 'interest', interest,
    'likes', likes, 'dislikes', dislikes, 'concubine', concubine, 'faction', faction,
    'armyId', army_id, 'armyName', army_name, 'deptId', dept_id, 'deptName', dept_name,
    'originArmyId', origin_army_id, 'originArmyName', origin_army_name, 'gaveBirth', gave_birth,
    'email', email, 'age', age, 'proxy', proxy, 'baseAttributes', base_attributes,
    'bonusAttributes', bonus_attributes, 'stateAttributes', state_attributes,
    'embedding', NULL::text, 'createdAt', created_at, 'updatedAt', updated_at, 'version', version
)";

fn failed(message: &str) -> Result<StoredReply, sqlx::Error> {
    Ok(StoredReply::Failed(message.into()))
}

fn unsupported() -> sqlx::Error {
    sqlx::Error::Protocol("queue is not a supported read".into())
}

async fn json_rows(pool: &PgPool, sql: String, argument: Option<&str>) -> Result<Vec<Value>, sqlx::Error> {
    let query = sqlx::query_scalar::<_, Json<Value>>(&sql);
    let query = match argument {
        Some(argument) => query.bind(argument),
        None => query,
    };
    Ok(query.fetch_all(pool).await?.into_iter().map(|Json(value)| value).collect())
}

pub struct WeaponReads {
    pool: PgPool,
}

impl WeaponReads {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn handle(
        &self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, sqlx::Error> {
        let payload = request.payload.as_ref().and_then(Value::as_str);
        match (queue, payload) {
            (Queue::WeaponGetAll, _) => {
                let rows = json_rows(&self.pool, format!("SELECT {WEAPON_JSON} FROM weapon"), None).await?;
                Ok(StoredReply::Completed(Value::Array(rows)))
            }
            (Queue::WeaponExists | Queue::WeaponGetByOwner | Queue::WeaponGetByName, None) => {
                failed("Expected a string payload")
            }
            (Queue::WeaponExists, Some(argument)) => {
                let exists = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM weapon WHERE weapon = $1)",
                )
                .bind(argument)
                .fetch_one(&self.pool)
                .await?;
                Ok(StoredReply::Completed(Value::Bool(exists)))
            }
            (Queue::WeaponGetByOwner, Some(argument)) => {
                let sql = format!("SELECT {WEAPON_JSON} FROM weapon WHERE owner = $1");
                let rows = json_rows(&self.pool, sql, Some(argument)).await?;
                Ok(StoredReply::Completed(Value::Array(rows)))
            }
            (Queue::WeaponGetByName, Some(argument)) => {
                let sql = format!("SELECT {WEAPON_JSON} FROM weapon WHERE weapon = $1");
                match json_rows(&self.pool, sql, Some(argument)).await?.pop() {
                    Some(weapon) => Ok(StoredReply::Completed(weapon)),
                    None => failed(&format!("武器不存在: {argument}")),
                }
            }
            _ => Err(unsupported()),
        }
    }
}

pub struct PeopleReads {
    pool: PgPool,
}

impl PeopleReads {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn handle(
        &self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, sqlx::Error> {
        let payload = request.payload.as_ref();
        match queue {
            Queue::PeopleGetAll => {
                let rows = json_rows(&self.pool, format!("SELECT {PEOPLE_JSON} FROM people"), None).await?;
                Ok(StoredReply::Completed(Value::Array(rows)))
            }
            Queue::PeopleGetNames => {
                let names = sqlx::query_scalar::<_, String>("SELECT name FROM people")
                    .fetch_all(&self.pool)
                    .await?;
                Ok(StoredReply::Completed(json!(names)))
            }
            Queue::PeopleGetByName => match payload.and_then(Value::as_str) {
                None => failed("Expected a string payload"),
                Some(name) => {
                    // Case-insensitive on purpose: PeopleRepository.findByNameIgnoreCase.
                    let sql = format!("SELECT {PEOPLE_JSON} FROM people WHERE LOWER(name) = LOWER($1)");
                    match json_rows(&self.pool, sql, Some(name)).await?.into_iter().next() {
                        Some(person) => Ok(StoredReply::Completed(person)),
                        None => failed(&format!("角色不存在: {name}")),
                    }
                }
            },
            Queue::PeopleBatchDamage => match batch_names(payload) {
                None => failed("計算批量傷害失敗: 無效的 payload 格式，預期為名稱列表"),
                Some(names) => self.batch_damage(names).await.map(StoredReply::Completed),
            },
            _ => Err(unsupported()),
        }
    }

    async fn batch_damage(&self, names: Vec<String>) -> Result<Value, sqlx::Error> {
        if names.is_empty() {
            return Ok(json!({"damageResults": {}, "notFoundNames": []}));
        }
        let mut people = HashMap::new();
        for row in sqlx::query(
            "SELECT name, COALESCE(physic_power, 0)::int8 AS physic, COALESCE(magic_power, 0)::int8 AS magic,
                    COALESCE(utility_power, 0)::int8 AS utility, attributes, state_attributes
             FROM people WHERE name = ANY($1)",
        )
        .bind(&names)
        .fetch_all(&self.pool)
        .await?
        {
            people.insert(
                row.try_get::<String, _>("name")?,
                Person {
                    power: row.try_get::<i64, _>("physic")?
                        + row.try_get::<i64, _>("magic")?
                        + row.try_get::<i64, _>("utility")?,
                    attributes: row.try_get("attributes")?,
                    state_attributes: row.try_get("state_attributes")?,
                },
            );
        }
        let mut weapons: HashMap<String, Vec<WeaponStats>> = HashMap::new();
        for row in sqlx::query(
            "SELECT owner, COALESCE(base_damage, 0)::int8 AS base, COALESCE(bonus_damage, 0)::int8 AS bonus,
                    bonus_attributes, state_attributes
             FROM weapon WHERE owner = ANY($1)",
        )
        .bind(&names)
        .fetch_all(&self.pool)
        .await?
        {
            weapons.entry(row.try_get("owner")?).or_default().push(WeaponStats {
                base_damage: row.try_get("base")?,
                bonus_damage: row.try_get("bonus")?,
                bonus_attributes: row.try_get("bonus_attributes")?,
                state_attributes: row.try_get("state_attributes")?,
            });
        }
        let mut damage_results = serde_json::Map::new();
        let mut not_found = Vec::new();
        for name in &names {
            match people.get(name) {
                Some(person) => {
                    let owned = weapons.get(name).map(Vec::as_slice).unwrap_or_default();
                    damage_results.insert(name.clone(), json!(calculate_damage(person, owned)));
                }
                None => not_found.push(name.clone()),
            }
        }
        Ok(json!({"damageResults": damage_results, "notFoundNames": not_found}))
    }
}

/// Jackson converts the payload to `List<String>`, coercing scalar numbers and booleans to text.
fn batch_names(payload: Option<&Value>) -> Option<Vec<String>> {
    payload?
        .as_array()?
        .iter()
        .map(|item| match item {
            Value::String(text) => Some(text.clone()),
            Value::Number(_) | Value::Bool(_) => Some(item.to_string()),
            _ => None,
        })
        .collect()
}

pub struct Person {
    /// physic + magic + utility power, nulls counted as 0.
    pub power: i64,
    pub attributes: Option<String>,
    pub state_attributes: Option<String>,
}

pub struct WeaponStats {
    pub base_damage: i64,
    pub bonus_damage: i64,
    pub bonus_attributes: Option<Vec<String>>,
    pub state_attributes: Option<Vec<String>>,
}

/// Default strategy, then BonusAttributeDamageDecorator, then StateEffectDamageDecorator
/// (the `@Primary` chain used by WeaponDamageService).
pub fn calculate_damage(person: &Person, weapons: &[WeaponStats]) -> i64 {
    let base = person.power + weapons.iter().map(|weapon| weapon.base_damage).sum::<i64>();
    if weapons.is_empty() {
        return base;
    }
    let bonus: i64 = weapons
        .iter()
        .filter(|weapon| contains(&weapon.bonus_attributes, &person.attributes))
        .map(|weapon| weapon.bonus_damage)
        .sum();
    let state: f64 = weapons
        .iter()
        .filter(|weapon| contains(&weapon.state_attributes, &person.state_attributes))
        .map(|weapon| weapon.base_damage as f64 * 0.05)
        .sum();
    java_round((base + bonus) as f64 + state)
}

fn contains(list: &Option<Vec<String>>, wanted: &Option<String>) -> bool {
    matches!((list, wanted), (Some(list), Some(wanted)) if list.contains(wanted))
}

/// Java's Math.round: floor(x + 0.5), so halves round toward positive infinity.
fn java_round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(power: i64, attributes: Option<&str>, state: Option<&str>) -> Person {
        Person {
            power,
            attributes: attributes.map(Into::into),
            state_attributes: state.map(Into::into),
        }
    }

    fn weapon(base: i64, bonus: i64, attributes: &[&str], state: &[&str]) -> WeaponStats {
        let list = |items: &[&str]| Some(items.iter().map(|item| item.to_string()).collect());
        WeaponStats {
            base_damage: base,
            bonus_damage: bonus,
            bonus_attributes: list(attributes),
            state_attributes: list(state),
        }
    }

    #[test]
    fn unarmed_damage_is_the_summed_power() {
        assert_eq!(calculate_damage(&person(16, Some("fire"), Some("burn")), &[]), 16);
    }

    #[test]
    fn bonus_and_state_matches_stack() {
        let weapons = [weapon(20, 7, &["fire"], &["burn"]), weapon(10, 99, &["water"], &["frozen"])];
        assert_eq!(calculate_damage(&person(16, Some("fire"), Some("burn")), &weapons), 54);
    }

    #[test]
    fn missing_person_attributes_never_match() {
        let weapons = [weapon(20, 7, &["fire"], &["burn"])];
        assert_eq!(calculate_damage(&person(0, None, None), &weapons), 20);
    }

    #[test]
    fn halves_round_up_like_java() {
        assert_eq!(java_round(17.5), 18);
        assert_eq!(java_round(-0.5), 0);
        assert_eq!(java_round(17.25), 17);
    }

    #[test]
    fn batch_names_coerce_scalars_and_reject_the_rest() {
        assert_eq!(
            batch_names(Some(&json!(["a", 1, true]))),
            Some(vec!["a".into(), "1".into(), "true".into()])
        );
        assert_eq!(batch_names(Some(&json!(["a", null]))), None);
        assert_eq!(batch_names(Some(&json!("a"))), None);
        assert_eq!(batch_names(None), None);
    }
}
