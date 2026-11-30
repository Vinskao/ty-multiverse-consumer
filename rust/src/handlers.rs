use crate::{
    delivery::{Queue, StoredReply},
    AsyncRequest,
};
use serde_json::Value;
use sqlx::{types::Json, PgPool};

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
        let argument = match (queue, payload) {
            (Queue::WeaponExists | Queue::WeaponGetByOwner, Some(value)) => value,
            (Queue::WeaponExists | Queue::WeaponGetByOwner, None) => {
                return Ok(StoredReply::Failed("Expected a string payload".into()));
            }
            _ => {
                return Err(sqlx::Error::Protocol(
                    "queue is not a supported weapon read".into(),
                ));
            }
        };
        match queue {
            Queue::WeaponExists => {
                let exists = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM weapon WHERE weapon = $1)",
                )
                .bind(argument)
                .fetch_one(&self.pool)
                .await?;
                Ok(StoredReply::Completed(Value::Bool(exists)))
            }
            Queue::WeaponGetByOwner => {
                let rows = sqlx::query_scalar::<_, Json<Value>>(
                    "SELECT jsonb_build_object(
                        'weapon', weapon, 'owner', owner, 'attributes', attributes,
                        'baseDamage', base_damage, 'bonusDamage', bonus_damage,
                        'bonusAttributes', bonus_attributes, 'stateAttributes', state_attributes,
                        'embedding', NULL::text, 'createdAt', created_at,
                        'updatedAt', updated_at, 'version', version
                     ) FROM weapon WHERE owner = $1",
                )
                .bind(argument)
                .fetch_all(&self.pool)
                .await?;
                Ok(StoredReply::Completed(Value::Array(
                    rows.into_iter().map(|Json(value)| value).collect(),
                )))
            }
            _ => unreachable!("validated queue"),
        }
    }
}
