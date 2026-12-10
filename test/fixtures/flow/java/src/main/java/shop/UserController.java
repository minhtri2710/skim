package shop;

import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.RestController;

@RestController
public class UserController {
    private final UserService userService;

    public UserController(UserService userService) {
        this.userService = userService;
    }

    @GetMapping("/users")
    public String rename(@RequestParam String name, @RequestParam String id) {
        String trimmed = name.trim();
        userService.rename(trimmed, Integer.parseInt(id));
        return "ok";
    }
}
