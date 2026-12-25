//! `entity.spin`, `entity:push`, `entity:force` and `entity:torque`: what moves things that fall.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{Error, UserDataFields, UserDataMethods, UserDataRegistry, Vector};

use crate::api::{EntityRef, vec3, vector};
use crate::host::Shove;
use crate::shared::Shared;

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_field_method_get("spin", move |_, this| {
        let spin = s.host(|host| host.spin(this.0))?;
        Ok(vector(spin.unwrap_or(Vec3::ZERO)))
    });
    let s = shared.clone();
    r.add_field_method_set("spin", move |_, this, spin: Vector| {
        s.need_control("spin", this.0)?;
        let spin = vec3("spin", spin)?;
        s.host(|host| host.set_spin(this.0, spin))?
            .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_field_method_get("mass", move |_, this| s.host(|host| host.mass(this.0)));

    for (name, call, lasts) in [
        ("push", "entity:push", false),
        ("force", "entity:force", true),
    ] {
        let s = shared.clone();
        r.add_method(
            name,
            move |_, this, (push, at): (Vector, Option<Vector>)| {
                s.need_control(call, this.0)?;
                let shove = Shove {
                    push: vec3("the push", push)?,
                    at: at.map(|at| vec3("the point", at)).transpose()?,
                    turn: Vec3::ZERO,
                    lasts,
                };
                s.host(|host| host.push(this.0, &shove))?
                    .map_err(Error::runtime)
            },
        );
    }
    let s = shared.clone();
    r.add_method("torque", move |_, this, turn: Vector| {
        s.need_control("entity:torque", this.0)?;
        let shove = Shove {
            turn: vec3("the torque", turn)?,
            lasts: true,
            ..Shove::default()
        };
        s.host(|host| host.push(this.0, &shove))?
            .map_err(Error::runtime)
    });
}
