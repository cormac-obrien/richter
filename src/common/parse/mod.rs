use bevy::log::trace;
use bevy::math::Vec3;
use pest::Parser as _;
use pest_derive::Parser;

#[derive(Parser)]
#[grammar = "common/parse/map.pest"]
struct MapEntitiesParser;

pub fn entities(
    input: &str,
) -> Result<impl Iterator<Item = impl Iterator<Item = (&str, &str)>>, Box<pest::error::Error<Rule>>>
{
    let input = input.strip_suffix('\0').unwrap_or(input);

    Ok(MapEntitiesParser::parse(Rule::map, input)?
        .filter_map(|p| match p.as_rule() {
            Rule::map => Some(p.into_inner()),
            rule => {
                trace!("Found {rule:?}");
                None
            }
        })
        .flatten()
        .filter_map(|p| match p.as_rule() {
            Rule::object => Some(p.into_inner()),
            rule => {
                trace!("Found {rule:?}");
                None
            }
        })
        .map(|pair| {
            pair.filter_map(|p| match p.as_rule() {
                Rule::key_value => {
                    let mut kv =
                        p.into_inner().filter(|pair| matches!(pair.as_rule(), Rule::string));

                    let k = kv
                        .next()
                        .unwrap()
                        .into_inner()
                        .filter_map(|pair| match pair.as_rule() {
                            Rule::string_inner => Some(pair.as_str()),
                            _ => None,
                        })
                        .next()
                        .unwrap();
                    let v = kv
                        .next()
                        .unwrap()
                        .into_inner()
                        .filter_map(|pair| match pair.as_rule() {
                            Rule::string_inner => Some(pair.as_str()),
                            _ => None,
                        })
                        .next()
                        .unwrap();

                    Some((k, v))
                }
                rule => {
                    trace!("Found {rule:?}");
                    None
                }
            })
        }))
}

pub fn vec3<S>(src: S) -> Vec3
where
    S: AsRef<str>,
{
    let src = src.as_ref();

    let mut components = src.split(" ");

    let x: f32 = components.next().and_then(|c| c.parse().ok()).unwrap_or_default();
    let y: f32 = components.next().and_then(|c| c.parse().ok()).unwrap_or_default();
    let z: f32 = components.next().and_then(|c| c.parse().ok()).unwrap_or_default();

    Vec3::new(x, y, z)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Vec<Vec<(&str, &str)>> {
        entities(input).unwrap().map(|entity| entity.collect()).collect()
    }

    #[test]
    fn backslashes_and_newlines_in_values() {
        // From `start.bsp`: backslashes must not end the parse (and drop the rest of the map).
        let map = "{\n\"classname\" \"trigger_onlyregistered\"\n\"message\" \"For registered users only!\\nPlay episode 1\"\n}\n{\n\"classname\" \"trigger_changelevel\"\n}\n";
        assert_eq!(
            parse(map),
            [
                vec![
                    ("classname", "trigger_onlyregistered"),
                    ("message", r"For registered users only!\nPlay episode 1"),
                ],
                vec![("classname", "trigger_changelevel")],
            ]
        );

        // Quoted strings can be multiline.
        assert_eq!(parse("{ \"a\" \"b\nc\" }"), [vec![("a", "b\nc")]]);
    }

    #[test]
    fn syntax_error_fails() {
        assert!(entities("{ \"a\" \"b\" } { \"unterminated").is_err());
    }
}
