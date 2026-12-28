//! A panel beside what has opened it, above everything else.

use iced::advanced::{
    Clipboard, Layout, Overlay, Shell, Widget, layout, overlay, renderer, widget,
};
use iced::{Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector, mouse};

use crate::app::Message;
use crate::ui::View;

const GAP: f32 = 4.0;
/// Between the panel and the edge of the window.
const MARGIN: f32 = 8.0;

struct Popover<'a> {
    /// What has opened the panel, and the panel itself if it is open.
    parts: Vec<View<'a>>,
    on_leave: Message,
}

/// Below `anchor` if there is room, otherwise above it.
pub fn popover<'a>(
    anchor: impl Into<View<'a>>,
    panel: Option<View<'a>>,
    on_leave: Message,
) -> View<'a> {
    let mut parts = vec![anchor.into()];
    parts.extend(panel);
    Element::new(Popover { parts, on_leave })
}

impl Widget<Message, Theme, Renderer> for Popover<'_> {
    fn size(&self) -> Size<Length> {
        self.parts[0].as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.parts[0].as_widget().size_hint()
    }

    fn children(&self) -> Vec<widget::Tree> {
        self.parts.iter().map(widget::Tree::new).collect()
    }

    fn diff(&self, tree: &mut widget::Tree) {
        tree.diff_children(&self.parts);
    }

    fn layout(
        &mut self,
        tree: &mut widget::Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let anchor = self.parts[0].as_widget_mut();
        anchor.layout(&mut tree.children[0], renderer, limits)
    }

    fn draw(
        &self,
        tree: &widget::Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let anchor = self.parts[0].as_widget();
        let tree = &tree.children[0];
        anchor.draw(tree, renderer, theme, style, layout, cursor, viewport);
    }

    fn operate(
        &mut self,
        tree: &mut widget::Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        let anchor = self.parts[0].as_widget_mut();
        anchor.operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut widget::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let anchor = self.parts[0].as_widget_mut();
        let tree = &mut tree.children[0];
        anchor.update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &widget::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let anchor = self.parts[0].as_widget();
        anchor.mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut widget::Tree,
        layout: Layout<'a>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, Message, Theme, Renderer>> {
        let anchor = layout.bounds() + translation;
        let mut parts = self.parts.iter_mut().zip(&mut tree.children);
        let (content, content_tree) = parts.next()?;
        let Some((panel, tree)) = parts.next() else {
            let content = content.as_widget_mut();
            return content.overlay(content_tree, layout, renderer, viewport, translation);
        };
        Some(overlay::Element::new(Box::new(Panel {
            anchor,
            panel,
            tree,
            on_leave: &self.on_leave,
        })))
    }
}

struct Panel<'a, 'b> {
    anchor: Rectangle,
    panel: &'b mut View<'a>,
    tree: &'b mut widget::Tree,
    on_leave: &'b Message,
}

/// Where a panel is, so that all of it can be seen.
fn place(anchor: Rectangle, panel: Size, window: Size) -> Vector {
    let from_left = anchor.x;
    let from_right = anchor.x + anchor.width - panel.width;
    let fits = from_left + panel.width + MARGIN <= window.width;
    let x = if fits { from_left } else { from_right };
    let below = anchor.y + anchor.height + GAP;
    let above = anchor.y - GAP - panel.height;
    let fits = below + panel.height + MARGIN <= window.height || above < MARGIN;
    let y = if fits { below } else { above };
    let within = |at: f32, size: f32, all: f32| at.min(all - MARGIN - size).max(MARGIN);
    Vector::new(
        within(x, panel.width, window.width),
        within(y, panel.height, window.height),
    )
}

impl Overlay<Message, Theme, Renderer> for Panel<'_, '_> {
    fn layout(&mut self, renderer: &Renderer, bounds: Size) -> layout::Node {
        let limits =
            layout::Limits::new(Size::ZERO, bounds).shrink(Size::new(2.0 * MARGIN, 2.0 * MARGIN));
        let panel = self.panel.as_widget_mut();
        let panel = panel.layout(self.tree, renderer, &limits);
        let at = place(self.anchor, panel.size(), bounds);
        panel.translate(at)
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        let panel = self.panel.as_widget();
        let viewport = layout.bounds();
        panel.draw(self.tree, renderer, theme, style, layout, cursor, &viewport);
    }

    fn operate(
        &mut self,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        let panel = self.panel.as_widget_mut();
        panel.operate(self.tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) {
        let panel = self.panel.as_widget_mut();
        let bounds = layout.bounds();
        panel.update(
            self.tree, event, layout, cursor, renderer, clipboard, shell, &bounds,
        );
        let is_press = matches!(event, Event::Mouse(mouse::Event::ButtonPressed(_)));
        if is_press && !shell.is_event_captured() {
            if !cursor.is_over(bounds) {
                shell.publish(self.on_leave.clone());
            }
            // What is below must not be pressed by accident.
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let bounds = layout.bounds();
        let panel = self.panel.as_widget();
        let interaction = panel.mouse_interaction(self.tree, layout, cursor, &bounds, renderer);
        match interaction {
            mouse::Interaction::None if cursor.is_over(bounds) => mouse::Interaction::Idle,
            interaction => interaction,
        }
    }

    fn overlay<'a>(
        &'a mut self,
        layout: Layout<'a>,
        renderer: &Renderer,
    ) -> Option<overlay::Element<'a, Message, Theme, Renderer>> {
        let panel = self.panel.as_widget_mut();
        let viewport = layout.bounds();
        panel.overlay(self.tree, layout, renderer, &viewport, Vector::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use iced::Point;

    use super::*;

    #[test]
    fn a_panel_stays_in_the_window() {
        let window = Size::new(1000.0, 800.0);
        let button = |x, y| Rectangle::new(Point::new(x, y), Size::new(30.0, 30.0));
        let panel = Size::new(200.0, 300.0);
        let below = place(button(100.0, 100.0), panel, window);
        assert_eq!(below, Vector::new(100.0, 134.0));
        let left = place(button(950.0, 100.0), panel, window);
        assert_eq!(left, Vector::new(780.0, 134.0));
        let above = place(button(100.0, 700.0), panel, window);
        assert_eq!(above, Vector::new(100.0, 396.0));
        let long = place(button(100.0, 400.0), Size::new(200.0, 700.0), window);
        assert_eq!(long, Vector::new(100.0, 92.0));
    }
}
